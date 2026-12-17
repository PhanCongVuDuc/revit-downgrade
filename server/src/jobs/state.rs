//! Shared synchronized state and filesystem path layout for jobs.

use super::types::{DEFAULT_DISK_BUDGET, Job, JobId};
use crate::clock::Clock;
use crate::eta::Eta;
use chrono::{DateTime, Utc};
use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::Notify;

#[derive(Default)]
pub(crate) struct Inner {
    pub(crate) jobs: HashMap<JobId, Job>,
    /// Creation times per IP, kept apart from the jobs so deleting a job does not reset the limit.
    pub(crate) history: HashMap<IpAddr, VecDeque<DateTime<Utc>>>,
    pub(crate) next_seq: u64,
}

pub(crate) struct SharedJobState {
    pub(crate) data_dir: PathBuf,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) inner: Mutex<Inner>,
    pub(crate) notify: Notify,
    pub(crate) disk_budget: u64,
    /// Learns how long conversions take, for the estimate shown while one runs.
    pub(crate) eta: Eta,
}

impl SharedJobState {
    pub(crate) fn new(data_dir: PathBuf, clock: Arc<dyn Clock>) -> Self {
        Self {
            data_dir,
            clock,
            inner: Mutex::new(Inner::default()),
            notify: Notify::new(),
            disk_budget: DEFAULT_DISK_BUDGET,
            eta: Eta::new(),
        }
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn paths(&self) -> JobPaths {
        JobPaths::new(self.data_dir.clone())
    }
}

/// Filesystem path resolver for job artifacts under a data directory.
#[derive(Debug, Clone)]
pub struct JobPaths {
    data_dir: PathBuf,
}

impl JobPaths {
    /// Creates a path resolver rooted at `data_dir`.
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir }
    }

    /// Root data directory of the server.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Directory holding every job's files.
    pub fn jobs_dir(&self) -> PathBuf {
        self.data_dir.join("jobs")
    }

    /// Working directory for a specific job.
    pub fn job_dir(&self, job: &Job) -> PathBuf {
        self.jobs_dir().join(job.id.to_string())
    }

    /// Path to the uploaded source file for a job.
    pub fn input_path(&self, job: &Job) -> PathBuf {
        self.job_dir(job).join(format!("in.{}", job.kind.ext()))
    }

    /// Path to the converted output file for a job.
    pub fn output_path(&self, job: &Job) -> PathBuf {
        self.job_dir(job).join(format!("out.{}", job.kind.ext()))
    }

    /// Path to the engine JSONL log file for a job.
    pub fn log_path(&self, job: &Job) -> PathBuf {
        self.job_dir(job).join("log.jsonl")
    }

    /// Where the original sent again for a "does not open" report is written.
    pub fn report_input_path(&self, job: &Job) -> PathBuf {
        self.job_dir(job)
            .join(format!("report-input.{}", job.kind.ext()))
    }
}
