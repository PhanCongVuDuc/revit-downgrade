//! Subprocess execution adapter for the external conversion engine CLI.

use super::contracts::{
    DowngradeRequest, EngineError, INCOMPLETE_MARK, Probe, detail, last_line, parse_dropped,
    parse_json,
};
use crate::model::DroppedElement;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

/// At most this much of each of stdout and stderr is kept; the rest is read and discarded.
pub(crate) const MAX_PIPE_BYTES: usize = 64 * 1024;
/// How long to keep reading pipes after the engine exits.
const PIPE_GRACE: Duration = Duration::from_secs(5);
/// At most this much of the engine log is read.
const MAX_LOG_BYTES: u64 = 64 * 1024 * 1024;

/// External conversion engine CLI runner with bounded pipes, timeouts, and cancellation.
#[derive(Debug, Clone)]
pub struct Engine {
    path: PathBuf,
    probe_limit: Duration,
    query_limit: Duration,
}

struct Captured {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl Engine {
    /// Fixed limits: 60 s for `probe`, 30 s for `capabilities` and `--version`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self::with_limits(path, Duration::from_secs(60), Duration::from_secs(30))
    }

    /// Creates an engine runner with custom probe and metadata query timeouts.
    pub fn with_limits(
        path: impl Into<PathBuf>,
        probe_limit: Duration,
        query_limit: Duration,
    ) -> Self {
        Self {
            path: path.into(),
            probe_limit,
            query_limit,
        }
    }

    /// First line of `--version`, or `"unknown"` on any failure.
    pub async fn version(&self) -> String {
        let mut cmd = Command::new(&self.path);
        cmd.arg("--version");
        match capture(cmd, Some(self.query_limit), None).await {
            Ok(c) if c.status.success() => String::from_utf8_lossy(&c.stdout)
                .lines()
                .next()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .unwrap_or_else(|| "unknown".into()),
            _ => "unknown".into(),
        }
    }

    /// Supported `(from, to)` year pairs.
    pub async fn capabilities(&self) -> Result<Vec<(u16, u16)>, EngineError> {
        #[derive(Deserialize)]
        struct Caps {
            pairs: Vec<(u16, u16)>,
        }
        let mut cmd = Command::new(&self.path);
        cmd.args(["capabilities", "--json"]);
        let c = capture(cmd, Some(self.query_limit), None).await?;
        check_status(&c)?;
        Ok(parse_json::<Caps>(&c.stdout)?.pairs)
    }

    /// Inspects a file's kind, version year, and valid downgrade targets.
    pub async fn probe(
        &self,
        file: &Path,
        cancel: CancellationToken,
    ) -> Result<Probe, EngineError> {
        let mut cmd = Command::new(&self.path);
        cmd.arg("probe").arg(file).arg("--json");
        let c = capture(cmd, Some(self.probe_limit), Some(cancel)).await?;
        if let Err(EngineError::Corrupt { detail, incomplete }) = check_status(&c) {
            #[derive(Deserialize)]
            struct Unreadable {
                incomplete: bool,
            }
            let said = serde_json::from_slice::<Unreadable>(&c.stdout).is_ok_and(|u| u.incomplete);
            return Err(EngineError::Corrupt {
                detail,
                incomplete: incomplete || said,
            });
        }
        check_status(&c)?;
        parse_json(&c.stdout)
    }

    /// Runs the downgrade CLI command and parses dropped elements from its log file.
    pub async fn downgrade(
        &self,
        req: DowngradeRequest,
        cancel: CancellationToken,
    ) -> Result<Vec<DroppedElement>, EngineError> {
        let mut cmd = Command::new(&self.path);
        cmd.arg("downgrade")
            .arg(&req.input)
            .arg("--to")
            .arg(req.target.to_string())
            .arg("--out")
            .arg(&req.output)
            .arg("--log")
            .arg(&req.log);
        let c = capture(cmd, Some(req.limit), Some(cancel)).await?;
        check_status(&c)?;
        let (log, truncated) = read_capped(&req.log, MAX_LOG_BYTES).await?;
        if truncated {
            tracing::warn!(
                cap_mib = MAX_LOG_BYTES >> 20,
                "engine log is over the size cap; the lines past it were ignored"
            );
        }
        Ok(parse_dropped(&String::from_utf8_lossy(&log)))
    }
}

fn check_status(c: &Captured) -> Result<(), EngineError> {
    match c.status.code() {
        Some(0) => Ok(()),
        Some(3) => Err(EngineError::Refused(last_line(&c.stderr))),
        Some(4) => {
            let detail = detail(&c.stderr);
            let incomplete = detail.contains(INCOMPLETE_MARK);
            Err(EngineError::Corrupt { detail, incomplete })
        }
        Some(5) => Err(EngineError::Failed(detail(&c.stderr))),
        code => Err(EngineError::Crashed(code, detail(&c.stderr))),
    }
}

/// Spawns `cmd` with bounded pipes and enforces timeout and cancellation.
async fn capture(
    mut cmd: Command,
    timeout: Option<Duration>,
    cancel: Option<CancellationToken>,
) -> Result<Captured, EngineError> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd.spawn()?;
    let pid = child.id();
    let out_buf = Arc::new(Mutex::new(Vec::new()));
    let err_buf = Arc::new(Mutex::new(Vec::new()));
    let mut out = tokio::spawn(read_bounded(
        child.stdout.take(),
        out_buf.clone(),
        MAX_PIPE_BYTES,
    ));
    let mut err = tokio::spawn(read_bounded(
        child.stderr.take(),
        err_buf.clone(),
        MAX_PIPE_BYTES,
    ));

    let outcome = wait_child(&mut child, timeout, cancel).await;
    match outcome {
        Ok(status) => {
            drain_pipes(pid, &mut out, &mut err).await;
            Ok(Captured {
                status,
                stdout: take(&out_buf),
                stderr: take(&err_buf),
            })
        }
        Err(e) => {
            kill_group(pid);
            let _ = child.kill().await;
            out.abort();
            err.abort();
            Err(e)
        }
    }
}

async fn wait_child(
    child: &mut tokio::process::Child,
    timeout: Option<Duration>,
    cancel: Option<CancellationToken>,
) -> Result<ExitStatus, EngineError> {
    let sleep = async {
        match timeout {
            Some(d) => tokio::time::sleep(d).await,
            None => std::future::pending().await,
        }
    };
    let cancelled = async {
        match &cancel {
            Some(t) => t.cancelled().await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        r = child.wait() => Ok(r?),
        () = sleep => Err(EngineError::TimedOut),
        () = cancelled => Err(EngineError::Cancelled),
    }
}

async fn drain_pipes(
    pid: Option<u32>,
    out: &mut tokio::task::JoinHandle<()>,
    err: &mut tokio::task::JoinHandle<()>,
) {
    let drained = tokio::time::timeout(PIPE_GRACE, async {
        let _ = (&mut *out).await;
        let _ = (&mut *err).await;
    })
    .await
    .is_ok();
    if !drained {
        kill_group(pid);
        out.abort();
        err.abort();
    }
}

/// On Unix, terminates the engine's process group using `kill -KILL -<pid>`.
#[cfg(unix)]
fn kill_group(pid: Option<u32>) {
    if let Some(pid) = pid {
        let _ = std::process::Command::new("kill")
            .args(["-KILL", &format!("-{pid}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(not(unix))]
fn kill_group(_pid: Option<u32>) {}

pub(crate) fn take(buf: &Mutex<Vec<u8>>) -> Vec<u8> {
    std::mem::take(&mut *buf.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Reads `r` to the end, keeping the first `max` bytes in `buf` and discarding the rest.
pub(crate) async fn read_bounded<R: AsyncRead + Unpin>(
    r: Option<R>,
    buf: Arc<Mutex<Vec<u8>>>,
    max: usize,
) {
    let Some(mut r) = r else { return };
    let mut chunk = [0u8; 8192];
    loop {
        match r.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                let mut b = buf.lock().unwrap_or_else(|e| e.into_inner());
                let room = max.saturating_sub(b.len());
                b.extend_from_slice(&chunk[..n.min(room)]);
            }
        }
    }
}

/// Reads at most `cap` bytes of a file, cut back to the last whole line when longer.
pub(crate) async fn read_capped(path: &Path, cap: u64) -> std::io::Result<(Vec<u8>, bool)> {
    let file = tokio::fs::File::open(path).await?;
    let mut buf = Vec::new();
    file.take(cap + 1).read_to_end(&mut buf).await?;
    if buf.len() as u64 <= cap {
        return Ok((buf, false));
    }
    buf.truncate(cap as usize);
    let keep = buf.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    buf.truncate(keep);
    Ok((buf, true))
}
