//! Retention, expiry, orphan detection, history pruning, and graceful shutdown for jobs.

use super::registry::JobRegistry;
use super::state::SharedJobState;
use super::types::{
    EXPIRED_RECORD_HOURS, HOUR_WINDOW_MIN, Job, JobId, UPLOAD_IDLE_MIN, UPLOAD_MAX_HOURS,
};
use crate::model::JobState;
use chrono::{DateTime, Duration, Utc};
use std::sync::Arc;

/// Manages retention sweeps, expiry, deletion, history pruning, and shutdown coordination.
#[derive(Clone)]
pub struct JobLifecycle {
    state: Arc<SharedJobState>,
}

impl JobLifecycle {
    pub(crate) fn new(state: Arc<SharedJobState>) -> Self {
        Self { state }
    }

    /// A copy of every job, for the retention sweep.
    pub fn snapshot(&self) -> Vec<Job> {
        self.state.lock().jobs.values().cloned().collect()
    }

    /// Turns a finished (done, failed or needs-check) job into `Expired`: its files are deleted and
    /// the record stays for 24 hours so clients receive 410 Gone.
    pub fn expire(&self, id: &JobId, now: DateTime<Utc>) -> bool {
        let Some(job) = self.mark_expired(id, now) else {
            return false;
        };
        self.delete_dir(&job);
        true
    }

    fn mark_expired(&self, id: &JobId, now: DateTime<Utc>) -> Option<Job> {
        let mut g = self.state.lock();
        let j = g.jobs.get_mut(id)?;
        if !matches!(
            j.state,
            JobState::Done | JobState::Failed | JobState::NeedsCheck
        ) {
            return None;
        }
        j.state = JobState::Expired;
        j.expires_at = Some(now + Duration::hours(EXPIRED_RECORD_HOURS));
        j.dropped = Vec::new();
        j.name = String::new();
        j.open_report = None;
        Some(j.clone())
    }

    /// Forgets the job and deletes its directory.
    pub fn remove(&self, id: &JobId) {
        let job = self.state.lock().jobs.remove(id);
        if let Some(j) = job {
            j.cancel.cancel();
            self.delete_dir(&j);
        }
    }

    /// Removes a job still waiting for its upload when idle past 1 hour or created past 6 hours.
    pub fn remove_stale_upload(&self, id: &JobId, now: DateTime<Utc>) -> bool {
        self.remove_if(id, |j| {
            j.state == JobState::WaitingUpload
                && (now - j.last_activity > Duration::minutes(UPLOAD_IDLE_MIN)
                    || now - j.created_at > Duration::hours(UPLOAD_MAX_HOURS))
        })
    }

    /// Removes a cancelled job that never started.
    pub fn remove_unstarted_cancelled(&self, id: &JobId) -> bool {
        self.remove_if(id, |j| {
            j.state == JobState::Cancelled && j.started_at.is_none()
        })
    }

    /// Removes an expired record whose 24-hour tombstone window has elapsed.
    pub fn remove_expired_before(&self, id: &JobId, now: DateTime<Utc>) -> bool {
        self.remove_if(id, |j| {
            j.state == JobState::Expired && j.expires_at.is_some_and(|t| t < now)
        })
    }

    /// Drops per-client history older than the hourly window, and clients left with none.
    pub fn prune_history(&self, now: DateTime<Utc>) {
        let window = Duration::minutes(HOUR_WINDOW_MIN);
        self.state
            .lock()
            .history
            .retain(|_, hist| prune_client_history(hist, now, window));
    }

    /// Number of clients with job history in the last hour.
    pub fn history_len(&self) -> usize {
        self.state.lock().history.len()
    }

    /// Cancels every job that has not finished, for graceful shutdown.
    pub fn cancel_all(&self) {
        let ids: Vec<JobId> = self
            .state
            .lock()
            .jobs
            .values()
            .filter(|j| {
                matches!(
                    j.state,
                    JobState::WaitingUpload | JobState::Queued | JobState::Running
                )
            })
            .map(|j| j.id)
            .collect();
        let registry = JobRegistry::new(self.state.clone());
        for id in ids {
            registry.cancel(&id);
        }
    }

    /// True while a cancelled job that was running is still waiting for its worker.
    pub fn has_cancelled_running(&self) -> bool {
        self.state
            .lock()
            .jobs
            .values()
            .any(|j| j.state == JobState::Cancelled && j.started_at.is_some())
    }

    /// True when a directory under `jobs/` belongs to no live job.
    pub fn is_orphan_dir(&self, name: &str) -> bool {
        let Ok(id) = name.parse::<JobId>() else {
            return true;
        };
        self.state
            .lock()
            .jobs
            .get(&id)
            .is_none_or(|j| j.state == JobState::Expired)
    }

    fn remove_if(&self, id: &JobId, cond: impl FnOnce(&Job) -> bool) -> bool {
        let Some(job) = self.take_if(id, cond) else {
            return false;
        };
        job.cancel.cancel();
        self.delete_dir(&job);
        true
    }

    fn take_if(&self, id: &JobId, cond: impl FnOnce(&Job) -> bool) -> Option<Job> {
        let mut g = self.state.lock();
        if !g.jobs.get(id).is_some_and(cond) {
            return None;
        }
        g.jobs.remove(id)
    }

    fn delete_dir(&self, job: &Job) {
        if let Err(e) = std::fs::remove_dir_all(self.state.paths().job_dir(job))
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(error = ?e.kind(), "could not remove job directory");
        }
    }
}

fn prune_client_history(
    hist: &mut std::collections::VecDeque<DateTime<Utc>>,
    now: DateTime<Utc>,
    window: Duration,
) -> bool {
    while hist.front().is_some_and(|t| now - *t >= window) {
        hist.pop_front();
    }
    !hist.is_empty()
}
