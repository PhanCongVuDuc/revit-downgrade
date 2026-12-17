//! Core job registry: creation, FIFO scheduling, completion, confirmation, and cancellation.

use super::admission::{
    build_job, check_confirm_limits, check_confirm_state, check_create_limits, validate_new_job,
};
use super::state::SharedJobState;
use super::types::{
    CancelOutcome, DONE_RETENTION_MIN, FAILED_RETENTION_MIN, Job, JobError, JobId,
    NEEDS_CHECK_RETENTION_MIN, NewJob, domain_err, rate_key,
};
use crate::model::{DomainError, DroppedElement, ErrorKind, ErrorStatus, JobState};
use chrono::{DateTime, Duration, Utc};
use std::net::IpAddr;
use std::sync::Arc;

/// Manages job creation, worker queue scheduling, state transitions, and cancellation.
#[derive(Clone)]
pub struct JobRegistry {
    state: Arc<SharedJobState>,
}

impl JobRegistry {
    pub(crate) fn new(state: Arc<SharedJobState>) -> Self {
        Self { state }
    }

    /// Validates limits and creates a new job in `WaitingUpload` state.
    pub fn create(&self, req: NewJob, ip: IpAddr, pairs: &[(u16, u16)]) -> Result<Job, DomainError> {
        validate_new_job(&req, pairs)?;
        let ip = rate_key(ip);
        let now = self.state.clock.now();
        let mut g = self.state.lock();
        check_create_limits(&mut g, ip, req.size, now, self.state.disk_budget)?;

        let id = JobId::try_random().map_err(|_| {
            domain_err(ErrorStatus::Internal, "internal", "Could not prepare the job.")
        })?;
        let job = build_job(id, req, ip, now, g.next_seq);
        if std::fs::create_dir_all(self.state.paths().job_dir(&job)).is_err() {
            return Err(domain_err(
                ErrorStatus::Internal,
                "internal",
                "Could not prepare the job.",
            ));
        }
        g.next_seq += 1;
        g.history.entry(ip).or_default().push_back(now);
        g.jobs.insert(id, job.clone());
        Ok(job)
    }

    /// Returns a snapshot of a job by identifier.
    pub fn get(&self, id: &JobId) -> Option<Job> {
        self.state.lock().jobs.get(id).cloned()
    }

    /// For a queued job: queued jobs created before it plus running jobs. Zero for any other state.
    pub fn position(&self, id: &JobId) -> Option<usize> {
        let g = self.state.lock();
        let job = g.jobs.get(id)?;
        if job.state != JobState::Queued {
            return Some(0);
        }
        let ahead = g
            .jobs
            .values()
            .filter(|j| match j.state {
                JobState::Running => true,
                JobState::Queued => (j.created_at, j.seq) < (job.created_at, job.seq),
                _ => false,
            })
            .count();
        Some(ahead)
    }

    /// Takes the oldest queued job (FIFO) and marks it running.
    pub fn take_next(&self) -> Option<Job> {
        let now = self.state.clock.now();
        let mut g = self.state.lock();
        let id = g
            .jobs
            .values()
            .filter(|j| j.state == JobState::Queued)
            .min_by_key(|j| (j.created_at, j.seq))
            .map(|j| j.id)?;
        let j = g.jobs.get_mut(&id)?;
        j.state = JobState::Running;
        j.started_at = Some(now);
        Some(j.clone())
    }

    /// Waits until a queued job is available and takes it.
    pub async fn next_job(&self) -> Job {
        loop {
            match self.wait_once().await {
                Some(j) => return j,
                None => continue,
            }
        }
    }

    async fn wait_once(&self) -> Option<Job> {
        let notified = self.state.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if let Some(j) = self.take_next() {
            return Some(j);
        }
        notified.await;
        None
    }

    /// Moves a running job to done or failed. Returns `true` only when that transition happened.
    pub fn finish(
        &self,
        id: &JobId,
        outcome: Result<Vec<DroppedElement>, (ErrorKind, String)>,
    ) -> bool {
        self.finish_with(id, outcome, 0)
    }

    /// Marks a running job done, recording the size of its converted file.
    pub fn finish_done(&self, id: &JobId, dropped: Vec<DroppedElement>, output_size: u64) -> bool {
        self.finish_with(id, Ok(dropped), output_size)
    }

    fn finish_with(
        &self,
        id: &JobId,
        outcome: Result<Vec<DroppedElement>, (ErrorKind, String)>,
        output_size: u64,
    ) -> bool {
        let now = self.state.clock.now();
        let mut g = self.state.lock();
        let Some(j) = g.jobs.get_mut(id) else {
            return false;
        };
        if j.state != JobState::Running {
            return false;
        }
        j.finished_at = Some(now);
        match outcome {
            Ok(dropped) => self.mark_done(j, dropped, output_size, now),
            Err((kind, message)) => mark_failed(j, kind, message, now),
        }
        true
    }

    fn mark_done(
        &self,
        j: &mut Job,
        dropped: Vec<DroppedElement>,
        output_size: u64,
        now: DateTime<Utc>,
    ) {
        if let Some(took) = j.started_at.and_then(|t| (now - t).to_std().ok()) {
            let steps = u32::from(j.year.saturating_sub(j.target));
            self.state.eta.observe(j.size, steps, took);
        }
        j.state = JobState::Done;
        j.dropped = dropped;
        j.output_size = output_size;
        j.expires_at = Some(now + Duration::minutes(DONE_RETENTION_MIN));
    }

    /// Moves a running job whose file the engine could not read to `NeedsCheck`.
    pub fn finish_needs_check(&self, id: &JobId, incomplete: bool) -> bool {
        let now = self.state.clock.now();
        let mut g = self.state.lock();
        let Some(j) = g.jobs.get_mut(id) else {
            return false;
        };
        if j.state != JobState::Running {
            return false;
        }
        j.state = JobState::NeedsCheck;
        j.incomplete = incomplete;
        j.finished_at = Some(now);
        j.expires_at = Some(now + Duration::minutes(NEEDS_CHECK_RETENTION_MIN));
        true
    }

    /// Queues a `NeedsCheck` job again once the user confirms the file opens in Revit.
    pub fn confirm(&self, id: &JobId) -> Result<(), DomainError> {
        self.requeue_confirmed(id)?;
        self.state.notify.notify_one();
        Ok(())
    }

    fn requeue_confirmed(&self, id: &JobId) -> Result<(), DomainError> {
        let mut g = self.state.lock();
        let (ip, size) = check_confirm_state(&g, id)?;
        check_confirm_limits(&g, ip, size, self.state.disk_budget)?;
        let Some(j) = g.jobs.get_mut(id) else {
            return Err(domain_err(
                ErrorStatus::NotFound,
                "not_found",
                "Job not found.",
            ));
        };
        j.state = JobState::Queued;
        j.confirmed_opens_in_revit = true;
        j.incomplete = false;
        j.started_at = None;
        j.finished_at = None;
        j.expires_at = None;
        Ok(())
    }

    /// Cancels a job that has not finished yet and signals its cancellation token.
    pub fn cancel(&self, id: &JobId) -> CancelOutcome {
        let now = self.state.clock.now();
        let mut g = self.state.lock();
        let Some(j) = g.jobs.get_mut(id) else {
            return CancelOutcome::NotFound;
        };
        apply_cancel(j, now)
    }

    /// True while a worker holds this job in `Running` state.
    pub fn is_running(&self, id: &JobId) -> bool {
        self.state
            .lock()
            .jobs
            .get(id)
            .is_some_and(|j| j.state == JobState::Running)
    }

    /// Remembers the keyed file identifier computed for a job.
    pub fn set_file_id(&self, id: &JobId, file_id: Option<String>) {
        if let Some(j) = self.state.lock().jobs.get_mut(id) {
            j.file_id = file_id;
        }
    }
}

fn mark_failed(j: &mut Job, kind: ErrorKind, message: String, now: DateTime<Utc>) {
    j.state = JobState::Failed;
    j.error = Some(JobError { kind, message });
    j.expires_at = Some(now + Duration::minutes(FAILED_RETENTION_MIN));
}

fn apply_cancel(j: &mut Job, now: DateTime<Utc>) -> CancelOutcome {
    let outcome = if j.state == JobState::Running {
        CancelOutcome::WasRunning
    } else {
        CancelOutcome::Other
    };
    j.cancel.cancel();
    if matches!(
        j.state,
        JobState::WaitingUpload | JobState::Queued | JobState::Running
    ) {
        j.state = JobState::Cancelled;
        j.finished_at = Some(now);
    }
    outcome
}
