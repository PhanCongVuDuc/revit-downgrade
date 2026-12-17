//! Upload progress tracking for job inputs and "does not open" report uploads.

use super::state::{Inner, SharedJobState};
use super::types::{
    FAILED_RETENTION_MIN, Job, JobError, JobId, MAX_WAITING_UPLOADS, OpenReport, OpenReportStart,
    UPLOAD_IDLE_MIN, disk_use, domain_err, is_open_upload, rate_key, server_full,
    uploads_in_progress,
};
use crate::model::{DomainError, ErrorKind, ErrorStatus, JobState};
use chrono::{DateTime, Duration, Utc};
use std::net::IpAddr;
use std::sync::Arc;

/// Tracks tus upload progress, upload completion, and "does not open" report upload sessions.
#[derive(Clone)]
pub struct JobUploadTracker {
    state: Arc<SharedJobState>,
}

impl JobUploadTracker {
    pub(crate) fn new(state: Arc<SharedJobState>) -> Self {
        Self { state }
    }

    /// Adds to the received byte counter, marks the upload as active and returns the new total.
    pub fn add_received(&self, id: &JobId, n: u64) -> u64 {
        let now = self.state.clock.now();
        match self.state.lock().jobs.get_mut(id) {
            Some(j) => {
                j.received += n;
                j.last_activity = now;
                j.received
            }
            None => 0,
        }
    }

    /// Transitions a waiting upload to `Queued` and wakes a worker.
    pub fn mark_uploaded(&self, id: &JobId) {
        if self.transition_waiting_to_queued(id) {
            self.state.notify.notify_one();
        }
    }

    fn transition_waiting_to_queued(&self, id: &JobId) -> bool {
        let mut g = self.state.lock();
        let Some(j) = g.jobs.get_mut(id) else {
            return false;
        };
        if j.state != JobState::WaitingUpload {
            return false;
        }
        j.state = JobState::Queued;
        true
    }

    /// Marks a job whose upload broke as failed; it is kept for 15 minutes.
    pub fn set_failed_upload(&self, id: &JobId, kind: ErrorKind, message: String) {
        let now = self.state.clock.now();
        if let Some(j) = self.state.lock().jobs.get_mut(id)
            && j.state == JobState::WaitingUpload
        {
            j.state = JobState::Failed;
            j.error = Some(JobError { kind, message });
            j.finished_at = Some(now);
            j.expires_at = Some(now + Duration::minutes(FAILED_RETENTION_MIN));
        }
    }

    /// Opens (or resumes) the upload of the original for a "does not open" report on a done job.
    pub fn open_report_start(
        &self,
        id: &JobId,
        size: u64,
        note: Option<String>,
        ip: IpAddr,
    ) -> Result<OpenReportStart, DomainError> {
        let ip = rate_key(ip);
        let now = self.state.clock.now();
        let mut g = self.state.lock();
        let needs_slot = validate_open_report_start(&g, id, size)?;
        if needs_slot {
            check_open_report_capacity(&g, ip, size, self.state.disk_budget)?;
        }
        let Some(j) = g.jobs.get_mut(id) else {
            return Err(domain_err(
                ErrorStatus::NotFound,
                "not_found",
                "Job not found.",
            ));
        };
        match &mut j.open_report {
            Some(open) => {
                open.note = note;
                Ok(OpenReportStart::Resumed)
            }
            None => {
                j.open_report = Some(OpenReport {
                    received: 0,
                    note,
                    last_activity: now,
                    ip,
                });
                Ok(OpenReportStart::Opened)
            }
        }
    }

    /// Adds to the received byte counter of an open report, marks it active, and returns the new total.
    pub fn open_report_add_received(&self, id: &JobId, n: u64) -> u64 {
        let now = self.state.clock.now();
        match self
            .state
            .lock()
            .jobs
            .get_mut(id)
            .and_then(|j| j.open_report.as_mut())
        {
            Some(open) => {
                open.received += n;
                open.last_activity = now;
                open.received
            }
            None => 0,
        }
    }

    /// Closes the open report of a job and deletes the partial original. The job itself stays.
    pub fn open_report_close(&self, id: &JobId) {
        self.close_open_report_if(id, |_| true);
    }

    /// Closes an open report that has received nothing for more than an hour, unless being finalized.
    pub fn close_idle_open_report(&self, id: &JobId, now: DateTime<Utc>) -> bool {
        self.close_open_report_if(id, |j| {
            !j.reporting
                && j.open_report
                    .as_ref()
                    .is_some_and(|o| now - o.last_activity > Duration::minutes(UPLOAD_IDLE_MIN))
        })
    }

    fn close_open_report_if(&self, id: &JobId, cond: impl FnOnce(&Job) -> bool) -> bool {
        let Some(job) = self.clear_open_report_if(id, cond) else {
            return false;
        };
        let path = self.state.paths().report_input_path(&job);
        if let Err(e) = std::fs::remove_file(&path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(error = ?e.kind(), "could not remove a partial report upload");
        }
        true
    }

    fn clear_open_report_if(&self, id: &JobId, cond: impl FnOnce(&Job) -> bool) -> Option<Job> {
        let mut g = self.state.lock();
        let j = g.jobs.get_mut(id)?;
        if j.open_report.is_none() || !cond(j) {
            return None;
        }
        j.open_report = None;
        Some(j.clone())
    }
}

fn validate_open_report_start(g: &Inner, id: &JobId, size: u64) -> Result<bool, DomainError> {
    let Some(j) = g.jobs.get(id) else {
        return Err(domain_err(
            ErrorStatus::NotFound,
            "not_found",
            "Job not found.",
        ));
    };
    match j.state {
        JobState::Done => {}
        JobState::Expired => {
            return Err(domain_err(
                ErrorStatus::Gone,
                "expired",
                "This job has expired.",
            ));
        }
        _ => {
            return Err(domain_err(
                ErrorStatus::Conflict,
                "not_done",
                "Only a finished conversion can be reported as not opening.",
            ));
        }
    }
    if j.reporting || j.report_code.is_some() {
        return Err(domain_err(
            ErrorStatus::Conflict,
            "already_reported",
            "This conversion was already reported.",
        ));
    }
    if size != j.size {
        return Err(domain_err(
            ErrorStatus::Conflict,
            "size_mismatch",
            "This is not the original file of this conversion.",
        ));
    }
    Ok(j.open_report.is_none())
}

fn check_open_report_capacity(
    g: &Inner,
    ip: IpAddr,
    size: u64,
    disk_budget: u64,
) -> Result<(), DomainError> {
    if g.jobs.values().filter(|j| is_open_upload(j, ip)).count() >= MAX_WAITING_UPLOADS {
        return Err(uploads_in_progress());
    }
    let in_use: u64 = g.jobs.values().map(disk_use).sum();
    if in_use.saturating_add(size) > disk_budget {
        return Err(server_full());
    }
    Ok(())
}
