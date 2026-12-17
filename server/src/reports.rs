//! Reports: files kept to fix what went wrong, for 7 days within a size cap.
//!
//! A report is one of two types, named by `report_type` in its `meta.json`:
//! - `failed`: a failed conversion, kept without the user doing anything.
//! - `does_not_open`: a converted file the user could not open in Revit.
//!
//! Marking a report fixed is done by placing `FIXED.md` in its directory.
//! `Reports::retain` counts it before anything is deleted.

mod desktop_intake;
mod retention;
mod storage;
#[cfg(test)]
mod tests;

pub use desktop_intake::{DeleteByTokenOutcome, DesktopReportInput, DesktopReportSaveRequest};
pub use storage::{
    REPORT_DOES_NOT_OPEN, REPORT_FAILED, ReportSaveRequest, UnopenableReportSaveRequest,
};

use crate::stats::Stats;
use chrono::{DateTime, Duration, Utc};
use retention::{FIXED_MARKER, retain_reports};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

const GIB: u64 = 1024 * 1024 * 1024;

/// Disk-backed report archive with 7-day retention and a total size cap.
#[derive(Debug)]
pub struct Reports {
    dir: PathBuf,
    max_bytes: u64,
    ttl: Duration,
    /// Held while deciding whether a file needs a report, making it and counting it.
    creating: Mutex<()>,
}

impl Reports {
    /// Reports under `dir`: 20 GiB in total, 7 days each.
    pub fn new(dir: PathBuf) -> Reports {
        Reports::with_limits(dir, 20 * GIB, Duration::days(7))
    }

    /// Creates a report store with custom size cap and TTL.
    pub fn with_limits(dir: PathBuf, max_bytes: u64, ttl: Duration) -> Reports {
        Reports {
            dir,
            max_bytes,
            ttl,
            creating: Mutex::new(()),
        }
    }

    /// Root directory where report folders are stored.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Serializes report creation and tracking across concurrent worker failures.
    pub fn exclusive(&self) -> MutexGuard<'_, ()> {
        self.creating.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The report made under this engine build that holds this file, if it is still there.
    pub fn holding(&self, stats: &Stats, file: &str) -> Option<String> {
        stats.known_report(file).filter(|code| self.exists(code))
    }

    /// True while the report's directory exists.
    pub fn exists(&self, code: &str) -> bool {
        self.dir.join(code).is_dir()
    }

    /// True when the report has been marked fixed with `FIXED.md`.
    pub fn has_fixed_marker(&self, code: &str) -> bool {
        self.dir.join(code).join(FIXED_MARKER).is_file()
    }

    /// Deletes a report. One that is already gone counts as deleted.
    pub fn remove(&self, code: &str) -> io::Result<()> {
        match fs::remove_dir_all(self.dir.join(code)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Moves a failed job's input (and optional log) into a new report and returns its code.
    pub fn create(&self, req: &ReportSaveRequest<'_>) -> io::Result<String> {
        storage::create_failed_report(&self.dir, req)
    }

    /// Creates a `does_not_open` report by moving the re-uploaded original and copying output/log.
    pub fn create_unopenable(&self, req: &UnopenableReportSaveRequest<'_>) -> io::Result<String> {
        storage::create_unopenable_report(&self.dir, req)
    }

    /// Commits a staged desktop report (`failed` or `does_not_open`) with its delete-token hash.
    pub fn commit_desktop_report(
        &self,
        spec: &DesktopReportSaveRequest<'_>,
        now: DateTime<Utc>,
    ) -> io::Result<String> {
        desktop_intake::commit_desktop(&self.dir, spec, now)
    }

    /// Verifies the SHA-256 hash of `delete_token` in constant time and removes the report on match.
    pub fn remove_with_delete_token(
        &self,
        code: &str,
        provided_sha256_hex: &str,
    ) -> io::Result<DeleteByTokenOutcome> {
        desktop_intake::remove_with_token(&self.dir, code, provided_sha256_hex)
    }

    /// Counts new `FIXED.md` markers, enforces age/size limits, and forgets deleted reports.
    pub fn retain(&self, stats: &Stats, now: DateTime<Utc>) {
        retain_reports(&self.dir, self.ttl, self.max_bytes, stats, now);
    }

    #[cfg(test)]
    pub(crate) fn enforce(&self, now: DateTime<Utc>) {
        retention::enforce_limits(&self.dir, self.ttl, self.max_bytes, now);
    }
}
