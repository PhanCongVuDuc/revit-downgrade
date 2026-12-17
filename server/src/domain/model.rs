//! Types shared across the server: job states, file kinds, errors, time budgets.

use serde::{Deserialize, Serialize};
use std::time::Duration;

const MIB: u64 = 1024 * 1024;

/// Lifecycle state of a conversion job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    WaitingUpload,
    Queued,
    Running,
    /// The engine could not read the file in its first check, before converting. Nothing is converted, kept or
    /// counted until the user confirms the file opens in Revit (`JobRegistry::confirm`).
    NeedsCheck,
    Done,
    Failed,
    Cancelled,
    Expired,
}

/// Supported Revit document kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    Rvt,
    Rte,
    Rfa,
    Rft,
}

impl FileKind {
    /// Detects the kind from the file extension (case-insensitive).
    pub fn from_name(name: &str) -> Option<FileKind> {
        let (_, ext) = name.rsplit_once('.')?;
        match ext.to_ascii_lowercase().as_str() {
            "rvt" => Some(FileKind::Rvt),
            "rte" => Some(FileKind::Rte),
            "rfa" => Some(FileKind::Rfa),
            "rft" => Some(FileKind::Rft),
            _ => None,
        }
    }

    /// Lowercase file extension without leading dot.
    pub fn ext(self) -> &'static str {
        match self {
            FileKind::Rvt => "rvt",
            FileKind::Rte => "rte",
            FileKind::Rfa => "rfa",
            FileKind::Rft => "rft",
        }
    }

    /// Human-readable label for the document kind.
    pub fn label(self) -> &'static str {
        match self {
            FileKind::Rvt => "Project",
            FileKind::Rte => "Project template",
            FileKind::Rfa => "Family",
            FileKind::Rft => "Family template",
        }
    }
}

/// Reason an element was omitted during conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DropReason {
    NoRule,
    RuleBroken,
    Cascade,
}

/// Public summary of a single omitted element.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DroppedElement {
    pub element_id: u64,
    pub class: String,
    pub reason: DropReason,
    pub cascade_from: Option<u64>,
}

/// Classified failure category exposed to clients and logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    Refused,
    Corrupt,
    Failed,
    Crashed,
    TimedOut,
    Mismatch,
    DiskFull,
}

impl ErrorKind {
    /// The wire name, e.g. `timed_out`.
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorKind::Refused => "refused",
            ErrorKind::Corrupt => "corrupt",
            ErrorKind::Failed => "failed",
            ErrorKind::Crashed => "crashed",
            ErrorKind::TimedOut => "timed_out",
            ErrorKind::Mismatch => "mismatch",
            ErrorKind::DiskFull => "disk_full",
        }
    }
}

/// Transport-neutral error category mapped by the HTTP layer to a status code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorStatus {
    BadRequest,
    Forbidden,
    NotFound,
    Conflict,
    Gone,
    PayloadTooLarge,
    UnprocessableEntity,
    TooManyRequests,
    InsufficientStorage,
    ServiceUnavailable,
    Internal,
}

/// Domain error carrying a transport-neutral status, stable error code, message, and optional retry delay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomainError {
    pub status: ErrorStatus,
    pub code: &'static str,
    pub message: String,
    pub retry_after_s: Option<u64>,
}

impl DomainError {
    /// Constructs a structured domain error without a retry delay.
    pub fn new(status: ErrorStatus, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            retry_after_s: None,
        }
    }

    /// Attaches a retry delay in seconds.
    pub fn retry_after(mut self, secs: u64) -> Self {
        self.retry_after_s = Some(secs);
        self
    }
}

fn mib_ceil(bytes: u64) -> u64 {
    bytes.div_ceil(MIB)
}

/// Hard limit for one conversion: 300 s + 4 s x ceil(MiB) x steps.
pub fn time_limit(bytes: u64, steps: u32) -> Duration {
    Duration::from_secs(300 + 4 * mib_ceil(bytes) * u64::from(steps))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    #[test]
    fn time_limit_rounds_mib_up() {
        assert_eq!(
            time_limit(149 * MIB, 2),
            Duration::from_secs(300 + 4 * 149 * 2)
        );
        assert_eq!(
            time_limit(149 * MIB + 1, 2),
            Duration::from_secs(300 + 4 * 150 * 2)
        );
    }

    #[test]
    fn file_kind_from_name() {
        assert_eq!(FileKind::from_name("A.RVT"), Some(FileKind::Rvt));
        assert_eq!(FileKind::from_name("b.rft"), Some(FileKind::Rft));
        assert_eq!(FileKind::from_name("c.txt"), None);
        assert_eq!(FileKind::from_name("noext"), None);
        assert_eq!(FileKind::Rte.ext(), "rte");
        assert_eq!(FileKind::Rfa.label(), "Family");
        assert_eq!(FileKind::Rvt.label(), "Project");
        assert_eq!(FileKind::Rte.label(), "Project template");
        assert_eq!(FileKind::Rft.label(), "Family template");
    }

    #[test]
    fn enums_serialize_snake_case() {
        assert_eq!(
            serde_json::to_string(&JobState::WaitingUpload).unwrap(),
            "\"waiting_upload\""
        );
        assert_eq!(
            serde_json::to_string(&ErrorKind::TimedOut).unwrap(),
            "\"timed_out\""
        );
        assert_eq!(
            serde_json::to_string(&JobState::NeedsCheck).unwrap(),
            "\"needs_check\""
        );
        assert_eq!(
            serde_json::to_string(&DropReason::NoRule).unwrap(),
            "\"no_rule\""
        );
        assert_eq!(serde_json::to_string(&FileKind::Rvt).unwrap(), "\"rvt\"");
        let d = DroppedElement {
            element_id: 7,
            class: "Wall".into(),
            reason: DropReason::Cascade,
            cascade_from: Some(3),
        };
        assert_eq!(
            serde_json::to_value(&d).unwrap(),
            serde_json::json!({"element_id":7,"class":"Wall","reason":"cascade","cascade_from":3})
        );
    }

    #[test]
    fn domain_error_captures_status_code_and_retry_delay() {
        let err = DomainError::new(ErrorStatus::TooManyRequests, "rate_limited", "Slow down")
            .retry_after(42);
        assert_eq!(err.status, ErrorStatus::TooManyRequests);
        assert_eq!(err.code, "rate_limited");
        assert_eq!(err.message, "Slow down");
        assert_eq!(err.retry_after_s, Some(42));

        let plain = DomainError::new(ErrorStatus::NotFound, "not_found", "x");
        assert_eq!(plain.retry_after_s, None);
    }
}
