//! Domain types, constants, and rate-limiting helpers for the job store.

use crate::model::{DomainError, DroppedElement, ErrorKind, ErrorStatus, FileKind, JobState};
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use std::net::{IpAddr, Ipv6Addr};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio_util::sync::CancellationToken;

pub(crate) const MAX_JOBS_PER_HOUR: usize = 5;
pub(crate) const MAX_WAITING_UPLOADS: usize = 2;
pub(crate) const MAX_QUEUED: usize = 20;
pub(crate) const DONE_RETENTION_MIN: i64 = 120;
/// How long a converted file can be downloaded, in seconds (`DONE_RETENTION_MIN`).
pub const OUTPUT_TTL_S: u64 = DONE_RETENTION_MIN as u64 * 60;
pub(crate) const FAILED_RETENTION_MIN: i64 = 15;
/// A job waiting for the user to check the file in Revit is kept this long, then expires like any other.
pub(crate) const NEEDS_CHECK_RETENTION_MIN: i64 = 60;
pub(crate) const EXPIRED_RECORD_HOURS: i64 = 24;
/// An unfinished upload (of a job, or of an open report) is dropped after this long without any accepted data.
pub(crate) const UPLOAD_IDLE_MIN: i64 = 60;
/// Maximum lifetime of an unfinished upload after job creation.
pub(crate) const UPLOAD_MAX_HOURS: i64 = 6;
pub(crate) const HOUR_WINDOW_MIN: i64 = 60;
/// Default for `JobStore::with_disk_budget`: 100 GiB.
pub(crate) const DEFAULT_DISK_BUDGET: u64 = 100 << 30;
pub(crate) const SERVER_FULL_RETRY_S: u64 = 600;

/// The address the per-client limits count by: IPv4 addresses one by one, IPv6 addresses by
/// their /64 network (one household or server usually holds a whole /64).
pub fn rate_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => {
            let s = v6.segments();
            IpAddr::V6(Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
        }
        v4 => v4,
    }
}

/// A 128-bit random identifier rendered as 32 lowercase hex characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct JobId([u8; 16]);

impl JobId {
    /// Generates a cryptographically random job identifier from the OS source.
    pub fn try_random() -> Result<JobId, getrandom::Error> {
        let mut b = [0u8; 16];
        getrandom::fill(&mut b)?;
        Ok(JobId(b))
    }

    /// Generates a random job identifier, falling back to a monotonic hash if the OS source fails.
    pub fn random() -> JobId {
        if let Ok(id) = Self::try_random() {
            return id;
        }
        static FALLBACK_COUNTER: AtomicU64 = AtomicU64::new(1);
        let seq = FALLBACK_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0u128, |d| d.as_nanos());
        let mut hasher = Sha256::new();
        hasher.update(seq.to_le_bytes());
        hasher.update(nanos.to_le_bytes());
        let digest = hasher.finalize();
        let mut out = [0u8; 16];
        out.copy_from_slice(&digest[..16]);
        JobId(out)
    }
}

impl std::fmt::Display for JobId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for b in self.0 {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

/// Error returned when a string is not a valid 32-character lowercase hex `JobId`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseJobIdError;

impl FromStr for JobId {
    type Err = ParseJobIdError;

    /// Accepts exactly 32 lowercase hex characters.
    fn from_str(s: &str) -> Result<JobId, ParseJobIdError> {
        let bytes = s.as_bytes();
        if bytes.len() != 32 {
            return Err(ParseJobIdError);
        }
        let digit = |c: u8| match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            _ => None,
        };
        let mut out = [0u8; 16];
        for (i, o) in out.iter_mut().enumerate() {
            *o = digit(bytes[2 * i]).ok_or(ParseJobIdError)? << 4
                | digit(bytes[2 * i + 1]).ok_or(ParseJobIdError)?;
        }
        Ok(JobId(out))
    }
}

/// Public failure payload stored on a failed job.
#[derive(Debug, Clone)]
pub struct JobError {
    pub kind: ErrorKind,
    pub message: String,
}

/// Full runtime record of a single conversion job.
#[derive(Debug, Clone)]
pub struct Job {
    pub id: JobId,
    pub name: String,
    pub size: u64,
    pub kind: FileKind,
    pub year: u16,
    pub target: u16,
    pub ip: IpAddr,
    pub state: JobState,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
    pub error: Option<JobError>,
    pub dropped: Vec<DroppedElement>,
    pub received: u64,
    /// Creation time, then the time of the last accepted upload chunk.
    pub last_activity: DateTime<Utc>,
    /// Size of the converted file once the job is done.
    pub output_size: u64,
    pub cancel: CancellationToken,
    pub report_code: Option<String>,
    /// This job's failure made `report_code`: its input is in there, and it may delete it.
    pub report_owned: bool,
    /// The report this job owned was deleted through it.
    pub report_deleted: bool,
    /// A report made under this engine build, from an earlier job, already holds this same file.
    pub already_reported: bool,
    /// Keyed hash of the file, once a failed or finished job has been identified.
    pub file_id: Option<String>,
    /// True while a report for this job is being written.
    pub reporting: bool,
    /// The original being sent again for a "does not open" report, while it uploads.
    pub open_report: Option<OpenReport>,
    /// In `NeedsCheck`: the file ends in a run of zero bytes, so it was most likely not fully downloaded or copied.
    pub incomplete: bool,
    /// The user said the file opens in Revit, after the first check could not read it.
    pub confirmed_opens_in_revit: bool,
    /// Insertion order, used to break ties in FIFO ordering.
    pub(crate) seq: u64,
}

/// Request value object for creating a new conversion job.
#[derive(Debug, Clone)]
pub struct NewJob {
    pub name: String,
    pub size: u64,
    pub kind: FileKind,
    pub year: u16,
    pub target: u16,
}

/// The upload of the original for a "does not open" report on a done job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenReport {
    pub received: u64,
    pub note: Option<String>,
    /// Opening time, then the time of the last accepted chunk.
    pub last_activity: DateTime<Utc>,
    /// Rate-limit key of the client sending the original; its uploads in progress count this one.
    pub ip: IpAddr,
}

/// Result of opening or resuming a "does not open" report upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenReportStart {
    Opened,
    /// The upload was already open; it continues from where it was.
    Resumed,
}

/// The two kinds of report: on a failed job, or on a done job whose file does not open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportKind {
    Failed,
    DoesNotOpen,
}

/// Result of attempting to atomically claim report creation for a job.
#[derive(Debug, Clone)]
pub enum ReportClaim {
    Claimed(Box<Job>),
    NotFound,
    /// A `Failed` report on a job that did not fail.
    NotFailed,
    /// A `DoesNotOpen` report on a job that is not done.
    NotDone,
    Expired,
    AlreadyReported,
}

/// Outcome of cancelling a job under the store lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelOutcome {
    WasRunning,
    Other,
    NotFound,
}

/// Disk space a job holds or has reserved: input plus output while it is unfinished, the
/// output once done (plus the original while it is sent again for a report), the input after a
/// failure, unless that moved to a report of this job.
pub(crate) fn disk_use(j: &Job) -> u64 {
    match j.state {
        JobState::WaitingUpload | JobState::Queued | JobState::Running => j.size.saturating_mul(2),
        JobState::NeedsCheck => j.size,
        JobState::Done if j.open_report.is_some() => j.output_size.saturating_add(j.size),
        JobState::Done => j.output_size,
        JobState::Failed if !j.report_owned => j.received,
        _ => 0,
    }
}

pub(crate) fn domain_err(status: ErrorStatus, code: &'static str, msg: &str) -> DomainError {
    DomainError::new(status, code, msg)
}

/// True for an upload still in progress from `ip`: a job of `ip` waiting for its file, or an open
/// report that `ip` is sending (whoever created the job).
pub(crate) fn is_open_upload(j: &Job, ip: IpAddr) -> bool {
    match (&j.state, &j.open_report) {
        (JobState::WaitingUpload, _) => j.ip == ip,
        (JobState::Done, Some(open)) => open.ip == ip,
        _ => false,
    }
}

pub(crate) fn uploads_in_progress() -> DomainError {
    domain_err(
        ErrorStatus::TooManyRequests,
        "uploads_in_progress",
        "Too many uploads in progress.",
    )
}

pub(crate) fn server_full() -> DomainError {
    domain_err(
        ErrorStatus::ServiceUnavailable,
        "server_full",
        "The server is busy with other files. Try again later.",
    )
    .retry_after(SERVER_FULL_RETRY_S)
}
