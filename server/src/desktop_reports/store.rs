//! Staging store and rate limiting for streaming desktop report uploads.

use crate::model::{DomainError, ErrorStatus, FileKind};
use chrono::{DateTime, Duration, Utc};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Mutex;

const STAGING_TTL_HOURS: i64 = 1;
const RATE_LIMIT_WINDOW_HOURS: i64 = 1;
const RATE_LIMIT_MAX_PER_IP: usize = 20;

/// Metadata for a staged desktop report awaiting its file parts and commit.
#[derive(Debug, Clone)]
pub(crate) struct StagedReport {
    pub(crate) upload_token: String,
    pub(crate) report_type: String,
    pub(crate) engine_version: String,
    pub(crate) kind: FileKind,
    pub(crate) input_size: u64,
    pub(crate) output_size: Option<u64>,
    pub(crate) year: Option<u16>,
    pub(crate) target: Option<u16>,
    pub(crate) error_kind: Option<String>,
    pub(crate) note: Option<String>,
    pub(crate) created_at: DateTime<Utc>,
    pub(crate) dir: PathBuf,
}

/// Validated metadata needed to allocate a desktop report staging session.
pub(crate) struct StagedReportInit {
    pub(crate) report_type: String,
    pub(crate) engine_version: String,
    pub(crate) kind: FileKind,
    pub(crate) input_size: u64,
    pub(crate) output_size: Option<u64>,
    pub(crate) year: Option<u16>,
    pub(crate) target: Option<u16>,
    pub(crate) error_kind: Option<String>,
    pub(crate) note: Option<String>,
}

/// Manages staging sessions and per-IP rate limits for desktop error reports.
#[derive(Debug)]
pub struct DesktopReportStore {
    staging_root: PathBuf,
    rate_limit_max: usize,
    inner: Mutex<StoreInner>,
}

#[derive(Debug, Default)]
struct StoreInner {
    uploads: HashMap<String, StagedReport>,
    ip_history: HashMap<IpAddr, VecDeque<DateTime<Utc>>>,
}

impl DesktopReportStore {
    /// Creates a store rooted at `staging_root` with the default per-IP hourly limit.
    pub fn new(staging_root: PathBuf) -> Self {
        Self::with_rate_limit(staging_root, RATE_LIMIT_MAX_PER_IP)
    }

    /// Creates a store with an explicit per-IP hourly limit (primarily for tests).
    pub fn with_rate_limit(staging_root: PathBuf, rate_limit_max: usize) -> Self {
        Self {
            staging_root,
            rate_limit_max,
            inner: Mutex::new(StoreInner::default()),
        }
    }

    /// Allocates a new staging directory and returns `(upload_id, upload_token)`.
    pub(crate) fn start_session(
        &self,
        init: StagedReportInit,
        ip: IpAddr,
        now: DateTime<Utc>,
    ) -> Result<(String, String), DomainError> {
        let upload_id = random_hex(16)?;
        let upload_token = random_hex(24)?;
        let dir = self.staging_root.join(&upload_id);

        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !check_rate_limit(&mut inner, ip, now, self.rate_limit_max) {
            return Err(DomainError::new(
                ErrorStatus::TooManyRequests,
                "rate_limited",
                "Too many reports submitted recently. Please try again later.",
            ));
        }
        std::fs::create_dir_all(&dir).map_err(|_| {
            DomainError::new(
                ErrorStatus::InsufficientStorage,
                "storage_error",
                "Could not prepare report storage.",
            )
        })?;
        inner.uploads.insert(
            upload_id.clone(),
            StagedReport {
                upload_token: upload_token.clone(),
                report_type: init.report_type,
                engine_version: init.engine_version,
                kind: init.kind,
                input_size: init.input_size,
                output_size: init.output_size,
                year: init.year,
                target: init.target,
                error_kind: init.error_kind,
                note: init.note,
                created_at: now,
                dir,
            },
        );
        Ok((upload_id, upload_token))
    }

    /// Verifies the upload session token in constant time and returns a snapshot of the session.
    pub(crate) fn authorize(&self, id: &str, provided_token: &str) -> Result<StagedReport, DomainError> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(staged) = inner.uploads.get(id) else {
            return Err(DomainError::new(
                ErrorStatus::NotFound,
                "not_found",
                "Upload session not found.",
            ));
        };
        if !constant_time_eq(staged.upload_token.as_bytes(), provided_token.as_bytes()) {
            return Err(DomainError::new(
                ErrorStatus::Forbidden,
                "forbidden",
                "Invalid upload token.",
            ));
        }
        Ok(staged.clone())
    }

    /// Removes a completed staging session from memory.
    pub(crate) fn remove_session(&self, id: &str) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .uploads
            .remove(id);
    }

    /// Removes abandoned staging uploads older than one hour.
    pub fn prune_stale(&self, now: DateTime<Utc>) {
        let stale_dirs = self.collect_stale_dirs(now);
        for dir in stale_dirs {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    fn collect_stale_dirs(&self, now: DateTime<Utc>) -> Vec<PathBuf> {
        let cutoff = now - Duration::hours(STAGING_TTL_HOURS);
        let rl_cutoff = now - Duration::hours(RATE_LIMIT_WINDOW_HOURS);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let removed = prune_expired_uploads(&mut inner.uploads, cutoff);
        prune_ip_history(&mut inner.ip_history, rl_cutoff);
        removed
    }
}

fn prune_expired_uploads(
    uploads: &mut HashMap<String, StagedReport>,
    cutoff: DateTime<Utc>,
) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    uploads.retain(|_, v| {
        if v.created_at < cutoff {
            removed.push(v.dir.clone());
            false
        } else {
            true
        }
    });
    removed
}

fn prune_ip_history(
    ip_history: &mut HashMap<IpAddr, VecDeque<DateTime<Utc>>>,
    cutoff: DateTime<Utc>,
) {
    ip_history.retain(|_, q| {
        while q.front().is_some_and(|t| *t < cutoff) {
            q.pop_front();
        }
        !q.is_empty()
    });
}

fn check_rate_limit(
    inner: &mut StoreInner,
    ip: IpAddr,
    now: DateTime<Utc>,
    max_per_window: usize,
) -> bool {
    let cutoff = now - Duration::hours(RATE_LIMIT_WINDOW_HOURS);
    let queue = inner.ip_history.entry(ip).or_default();
    while queue.front().is_some_and(|t| *t < cutoff) {
        queue.pop_front();
    }
    if queue.len() >= max_per_window {
        return false;
    }
    queue.push_back(now);
    true
}

pub(crate) fn random_hex(bytes: usize) -> Result<String, DomainError> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).map_err(|_| {
        DomainError::new(
            ErrorStatus::Internal,
            "rng_error",
            "Could not generate upload credentials.",
        )
    })?;
    Ok(hex_encode(&buf))
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub(crate) fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex_encode(&hasher.finalize())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}
