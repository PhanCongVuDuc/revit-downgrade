//! Engine CLI contracts, error classification, message sanitization, and log parsing.

use crate::model::{DropReason, DroppedElement, ErrorKind, FileKind};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::time::Duration;

const MAX_MESSAGE_CHARS: usize = 300;
/// This many of the last lines of stderr are kept for diagnostics.
const DETAIL_LINES: usize = 5;
/// What the engine writes to stderr when a file it cannot read ends in a run of zero bytes (CLI contract).
pub const INCOMPLETE_MARK: &str = "file appears incomplete";

/// Structured error returned by the external conversion engine adapter.
#[derive(Debug)]
pub enum EngineError {
    Refused(String),
    /// The file could not be read. `detail` is the last lines of stderr; never shown to users.
    Corrupt {
        detail: String,
        incomplete: bool,
    },
    Failed(String),
    /// Exit code, or `None` when a signal ended the process.
    Crashed(Option<i32>, String),
    TimedOut,
    Cancelled,
    Io(std::io::Error),
}

impl EngineError {
    /// The user-facing error kind; `None` when the job was cancelled by the user.
    pub fn kind(&self) -> Option<ErrorKind> {
        match self {
            EngineError::Refused(_) => Some(ErrorKind::Refused),
            EngineError::Corrupt { .. } => Some(ErrorKind::Corrupt),
            EngineError::Failed(_) | EngineError::Io(_) => Some(ErrorKind::Failed),
            EngineError::Crashed(..) => Some(ErrorKind::Crashed),
            EngineError::TimedOut => Some(ErrorKind::TimedOut),
            EngineError::Cancelled => None,
        }
    }

    /// The engine's exit code behind this error, when it exited by itself.
    pub fn exit_code(&self) -> Option<i32> {
        match self {
            EngineError::Refused(_) => Some(3),
            EngineError::Corrupt { .. } => Some(4),
            EngineError::Failed(_) => Some(5),
            EngineError::Crashed(code, _) => *code,
            _ => None,
        }
    }

    /// What the engine or the system said about this failure, when anything.
    pub fn detail(&self) -> Option<String> {
        match self {
            EngineError::Corrupt { detail: d, .. }
            | EngineError::Failed(d)
            | EngineError::Crashed(_, d) => Some(d.clone()).filter(|d| !d.is_empty()),
            EngineError::Io(e) => Some(e.to_string()),
            _ => None,
        }
    }
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EngineError::Refused(m) => write!(f, "refused: {m}"),
            EngineError::Corrupt { .. } => f.write_str("file is corrupt or unreadable"),
            EngineError::Failed(_) => f.write_str("conversion failed"),
            EngineError::Crashed(..) => f.write_str("engine crashed"),
            EngineError::TimedOut => f.write_str("time limit exceeded"),
            EngineError::Cancelled => f.write_str("cancelled"),
            EngineError::Io(e) => write!(f, "engine i/o error: {e}"),
        }
    }
}

impl std::error::Error for EngineError {}

impl From<std::io::Error> for EngineError {
    fn from(e: std::io::Error) -> Self {
        EngineError::Io(e)
    }
}

/// Output of `engine probe --json`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Probe {
    pub kind: FileKind,
    pub year: u16,
    pub targets: Vec<u16>,
}

/// Request value object for running `engine downgrade`.
#[derive(Debug, Clone)]
pub struct DowngradeRequest {
    pub input: PathBuf,
    pub output: PathBuf,
    pub log: PathBuf,
    pub target: u16,
    pub limit: Duration,
}

pub(crate) fn parse_json<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T, EngineError> {
    serde_json::from_slice(bytes)
        .map_err(|e| EngineError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e)))
}

/// The last non-blank lines of stderr, before path redaction and truncation.
pub(crate) fn detail(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let mut lines: Vec<&str> = text
        .lines()
        .rev()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(DETAIL_LINES)
        .collect();
    lines.reverse();
    lines.join("\n")
}

pub(crate) fn last_line(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let line = text
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    line.chars().take(MAX_MESSAGE_CHARS).collect()
}

/// Makes an engine message safe to show to users: file system paths (and the data directory)
/// are replaced with `[path]`, and the result is at most 300 characters.
pub fn public_message(raw: &str, data_dir: &Path) -> String {
    let mut text = raw.to_string();
    let dir = data_dir.to_string_lossy();
    if !dir.is_empty() {
        text = text.replace(dir.as_ref(), "[path]");
    }
    let words: Vec<&str> = text
        .split_whitespace()
        .map(|w| if looks_like_path(w) { "[path]" } else { w })
        .collect();
    words.join(" ").chars().take(MAX_MESSAGE_CHARS).collect()
}

pub(crate) fn looks_like_path(word: &str) -> bool {
    let w = word.trim_matches(|c: char| "\"'`()[]{}<>,;:".contains(c));
    let b = w.as_bytes();
    let drive =
        b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/');
    drive
        || (w.starts_with('/') && w.len() > 1)
        || w.starts_with("~/")
        || w.contains('\\')
        || w.matches('/').count() >= 2
}

#[derive(Deserialize)]
struct LogLine {
    #[serde(rename = "type")]
    ty: String,
    id: Option<u64>,
    class: Option<String>,
    reason: Option<DropReason>,
    cascade_from: Option<u64>,
}

/// Keeps only well-formed `element_dropped` lines and only their four public fields.
pub(crate) fn parse_dropped(log: &str) -> Vec<DroppedElement> {
    log.lines()
        .filter_map(|l| serde_json::from_str::<LogLine>(l).ok())
        .filter(|l| l.ty == "element_dropped")
        .filter_map(|l| {
            Some(DroppedElement {
                element_id: l.id?,
                class: l.class?,
                reason: l.reason?,
                cascade_from: l.cascade_from,
            })
        })
        .collect()
}
