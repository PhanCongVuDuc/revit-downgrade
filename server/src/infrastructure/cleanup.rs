//! Retention: periodic removal of expired jobs, abandoned uploads and old reports.

use crate::clock::Clock;
use crate::desktop_reports::DesktopReportStore;
use crate::errors::ErrorLog;
use crate::jobs::JobStore;
use crate::model::JobState;
use crate::reports::Reports;
use crate::stats::Stats;
use chrono::{DateTime, Utc};
use std::io;
use std::path::Path;
use std::sync::Arc;
use tokio::task::JoinHandle;

const SWEEP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

/// Empties `<data>/jobs` (creating it when missing). Jobs never survive a restart.
pub fn wipe_jobs_dir(data: &Path) -> io::Result<()> {
    let jobs = data.join("jobs");
    match std::fs::remove_dir_all(&jobs) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    std::fs::create_dir_all(&jobs)
}

/// One retention pass. Queued and running jobs are never touched. Every decision is made by
/// the store under its lock, so a job that changed state since the snapshot is left alone.
pub fn sweep(
    store: &JobStore,
    reports: &Reports,
    stats: &Stats,
    errors: &ErrorLog,
    now: DateTime<Utc>,
) {
    let lifecycle = store.lifecycle();
    let uploads = store.uploads();
    for job in lifecycle.snapshot() {
        match job.state {
            JobState::WaitingUpload => {
                lifecycle.remove_stale_upload(&job.id, now);
            }
            JobState::Done | JobState::Failed | JobState::NeedsCheck
                if job.expires_at.is_some_and(|t| t < now) =>
            {
                lifecycle.expire(&job.id, now);
            }
            JobState::Done if job.open_report.is_some() => {
                uploads.close_idle_open_report(&job.id, now);
            }
            JobState::Expired => {
                lifecycle.remove_expired_before(&job.id, now);
            }
            JobState::Cancelled => {
                lifecycle.remove_unstarted_cancelled(&job.id);
            }
            _ => {}
        }
    }
    lifecycle.prune_history(now);
    remove_orphans(store);
    reports.retain(stats, now);
    errors.prune(now);
}

/// Retries deletions that failed earlier: directories of unknown or expired jobs.
fn remove_orphans(store: &JobStore) {
    let Ok(entries) = std::fs::read_dir(store.paths().jobs_dir()) else {
        return;
    };
    let lifecycle = store.lifecycle();
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            remove_path(&entry.path());
            continue;
        };
        if lifecycle.is_orphan_dir(&name) {
            remove_path(&entry.path());
        }
    }
}

fn remove_path(path: &Path) {
    let result = if path.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    if let Err(e) = result
        && e.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(error = ?e.kind(), "could not remove an orphaned entry");
    }
}

/// Runs `sweep` every minute on a blocking thread, since it works on the file system.
pub fn spawn_cleanup(
    store: Arc<JobStore>,
    reports: Arc<Reports>,
    desktop_reports: Arc<DesktopReportStore>,
    stats: Arc<Stats>,
    errors: Arc<ErrorLog>,
    clock: Arc<dyn Clock>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(SWEEP_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            run_cleanup_tick(
                store.clone(),
                reports.clone(),
                desktop_reports.clone(),
                stats.clone(),
                errors.clone(),
                clock.now(),
            )
            .await;
        }
    })
}

async fn run_cleanup_tick(
    store: Arc<JobStore>,
    reports: Arc<Reports>,
    desktop_reports: Arc<DesktopReportStore>,
    stats: Arc<Stats>,
    errors: Arc<ErrorLog>,
    now: DateTime<Utc>,
) {
    let result = tokio::task::spawn_blocking(move || {
        sweep(&store, &reports, &stats, &errors, now);
        desktop_reports.prune_stale(now);
    })
    .await;
    if result.is_err() {
        tracing::error!("retention sweep panicked");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::ManualClock;

    #[test]
    fn startup_and_sweeps_leave_statistics_alone() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let now = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        let stats = Stats::open(data.join("stats"), now);
        stats.record_success("203.0.113.7".parse().unwrap(), None, 2024);
        let stats_file = data.join("stats").join("stats.json");
        let key_file = data.join("stats").join("key");
        let (before_stats, before_key) = (
            std::fs::read(&stats_file).unwrap(),
            std::fs::read(&key_file).unwrap(),
        );

        let report = data.join("reports").join("R-OLD");
        std::fs::create_dir_all(&report).unwrap();
        std::fs::write(report.join("input.rvt"), vec![0u8; 64]).unwrap();
        let reports = Reports::with_limits(data.join("reports"), 1, chrono::Duration::days(30));

        wipe_jobs_dir(data).unwrap();
        let store = JobStore::new(data.to_path_buf(), Arc::new(ManualClock::new(now)));
        let later = now + chrono::Duration::days(60);
        let errors = ErrorLog::new(data.join("errors"));
        sweep(&store, &reports, &stats, &errors, now);
        sweep(&store, &reports, &stats, &errors, later);
        wipe_jobs_dir(data).unwrap();

        assert!(!report.exists());
        assert_eq!(std::fs::read(&stats_file).unwrap(), before_stats);
        assert_eq!(std::fs::read(&key_file).unwrap(), before_key);
    }
}
