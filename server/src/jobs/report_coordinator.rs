//! Report claim and metadata coordination for jobs.

use super::state::SharedJobState;
use super::types::{JobId, ReportClaim, ReportKind};
use crate::model::JobState;
use std::sync::Arc;

/// Coordinates exclusive report creation claims and report flags on job records.
#[derive(Clone)]
pub struct JobReportCoordinator {
    state: Arc<SharedJobState>,
}

impl JobReportCoordinator {
    pub(crate) fn new(state: Arc<SharedJobState>) -> Self {
        Self { state }
    }

    /// Atomically claims the right to write a report of `kind`: on a failed job for `Failed`, on
    /// a done job for `DoesNotOpen`. Only one caller at a time (and only once per job, whatever
    /// the kind) gets `Claimed`; `release_report` gives the claim back.
    pub fn claim_report(&self, id: &JobId, kind: ReportKind) -> ReportClaim {
        let mut g = self.state.lock();
        let Some(j) = g.jobs.get_mut(id) else {
            return ReportClaim::NotFound;
        };
        match (j.state, kind) {
            (JobState::Failed, ReportKind::Failed) | (JobState::Done, ReportKind::DoesNotOpen) => {}
            (JobState::Expired, _) => return ReportClaim::Expired,
            (_, ReportKind::Failed) => return ReportClaim::NotFailed,
            (_, ReportKind::DoesNotOpen) => return ReportClaim::NotDone,
        }
        if j.reporting || j.report_code.is_some() || j.already_reported {
            return ReportClaim::AlreadyReported;
        }
        j.reporting = true;
        ReportClaim::Claimed(Box::new(j.clone()))
    }

    /// Releases an in-flight report claim after a failed attempt.
    pub fn release_report(&self, id: &JobId) {
        if let Some(j) = self.state.lock().jobs.get_mut(id) {
            j.reporting = false;
        }
    }

    /// Records the report code of a job and closes its open report, if any; false when the job
    /// is gone or already has one.
    pub fn set_report_code(&self, id: &JobId, code: String) -> bool {
        match self.state.lock().jobs.get_mut(id) {
            Some(j) if j.report_code.is_none() => {
                j.report_code = Some(code);
                j.reporting = false;
                j.open_report = None;
                true
            }
            _ => false,
        }
    }

    /// Records that the job's failure created its report.
    pub fn set_report_owned(&self, id: &JobId) {
        if let Some(j) = self.state.lock().jobs.get_mut(id) {
            j.report_owned = true;
        }
    }

    /// Records that the report owned by this job was deleted.
    pub fn set_report_deleted(&self, id: &JobId) {
        if let Some(j) = self.state.lock().jobs.get_mut(id) {
            j.report_deleted = true;
        }
    }

    /// Records that this job's file is already in a report, so it cannot be reported again.
    pub fn set_already_reported(&self, id: &JobId) {
        if let Some(j) = self.state.lock().jobs.get_mut(id) {
            j.already_reported = true;
        }
    }
}
