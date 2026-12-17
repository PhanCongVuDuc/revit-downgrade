//! In-memory job store facade delegating to cohesive registry, upload, report, and lifecycle collaborators.

mod admission;
mod lifecycle;
mod registry;
mod report_coordinator;
mod state;
#[cfg(test)]
mod tests;
mod types;
mod upload_tracker;

pub use lifecycle::JobLifecycle;
pub use registry::JobRegistry;
pub use report_coordinator::JobReportCoordinator;
pub use state::JobPaths;
pub use types::{
    CancelOutcome, Job, JobError, JobId, NewJob, OUTPUT_TTL_S, OpenReport, OpenReportStart,
    ParseJobIdError, ReportClaim, ReportKind, rate_key,
};
pub use upload_tracker::JobUploadTracker;

use crate::clock::Clock;
use crate::model::DomainError;
use chrono::{DateTime, Utc};
use state::SharedJobState;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Thin facade over the shared job store state and its cohesive domain collaborators.
pub struct JobStore {
    state: Arc<SharedJobState>,
}

impl JobStore {
    /// Creates an empty job store rooted at `data_dir` using `clock`.
    pub fn new(data_dir: PathBuf, clock: Arc<dyn Clock>) -> JobStore {
        JobStore {
            state: Arc::new(SharedJobState::new(data_dir, clock)),
        }
    }

    /// Sets how many bytes all live jobs may use together.
    pub fn with_disk_budget(mut self, bytes: u64) -> JobStore {
        if let Some(shared) = Arc::get_mut(&mut self.state) {
            shared.disk_budget = bytes;
        }
        self
    }

    /// Path resolver for job files under the store's data directory.
    pub fn paths(&self) -> JobPaths {
        self.state.paths()
    }

    /// Collaborator managing job creation, queue scheduling, completion, and cancellation.
    pub fn registry(&self) -> JobRegistry {
        JobRegistry::new(self.state.clone())
    }

    /// Collaborator managing tus upload progress and open report uploads.
    pub fn uploads(&self) -> JobUploadTracker {
        JobUploadTracker::new(self.state.clone())
    }

    /// Collaborator managing exclusive report claims and report status flags.
    pub fn reports(&self) -> JobReportCoordinator {
        JobReportCoordinator::new(self.state.clone())
    }

    /// Collaborator managing retention, expiry, deletion, history pruning, and shutdown.
    pub fn lifecycle(&self) -> JobLifecycle {
        JobLifecycle::new(self.state.clone())
    }

    /// How long a conversion of `bytes` over `steps` versions is expected to take.
    pub fn estimate(&self, bytes: u64, steps: u32) -> std::time::Duration {
        self.state.eta.estimate(bytes, steps)
    }

    /// Root data directory of the store.
    pub fn data_dir(&self) -> &Path {
        &self.state.data_dir
    }

    /// Current timestamp according to the store's clock.
    pub fn now(&self) -> DateTime<Utc> {
        self.state.clock.now()
    }

    /// Creates a new job waiting for upload (delegates to `JobRegistry::create`).
    pub fn create(&self, req: NewJob, ip: IpAddr, pairs: &[(u16, u16)]) -> Result<Job, DomainError> {
        self.registry().create(req, ip, pairs)
    }

    /// Returns a job snapshot by id (delegates to `JobRegistry::get`).
    pub fn get(&self, id: &JobId) -> Option<Job> {
        self.registry().get(id)
    }

    /// Cancels a job atomically (delegates to `JobRegistry::cancel`).
    pub fn cancel(&self, id: &JobId) -> CancelOutcome {
        self.registry().cancel(id)
    }

    /// Forgets a job and removes its directory (delegates to `JobLifecycle::remove`).
    pub fn remove(&self, id: &JobId) {
        self.lifecycle().remove(id);
    }
}
