//! Worker loop that pulls queued jobs and runs probe + downgrade via the engine.

use super::outcome::{
    FailureNotice, OutcomeRecorder, fail, finish_error, identify, needs_check, record_success,
    remove_file, steps,
};
use crate::engine::{DowngradeRequest, Engine, EngineError, Probe};
use crate::errors::ErrorLog;
use crate::jobs::{Job, JobStore};
use crate::model::{ErrorKind, time_limit};
use crate::reports::Reports;
use crate::stats::Stats;
use std::sync::Arc;
use tokio::task::JoinHandle;

/// Starts `n` workers; each takes queued jobs one at a time, forever.
pub fn spawn_workers(
    n: usize,
    store: Arc<JobStore>,
    engine: Arc<Engine>,
    stats: Arc<Stats>,
    reports: Arc<Reports>,
    errors: Arc<ErrorLog>,
    engine_version: Arc<String>,
) -> Vec<JoinHandle<()>> {
    (0..n)
        .map(|_| {
            let store = store.clone();
            let engine = engine.clone();
            let counts = OutcomeRecorder {
                stats: stats.clone(),
                reports: reports.clone(),
                errors: errors.clone(),
                engine_version: engine_version.clone(),
            };
            tokio::spawn(worker_loop(store, engine, counts))
        })
        .collect()
}

async fn worker_loop(store: Arc<JobStore>, engine: Arc<Engine>, counts: OutcomeRecorder) {
    loop {
        let job = store.registry().next_job().await;
        let for_panic = job.clone();
        // Run each job in its own task so a panic cannot terminate this worker loop.
        let run = tokio::spawn(run_job(store.clone(), engine.clone(), counts.clone(), job));
        if run.await.is_err() {
            let notice = FailureNotice {
                kind: ErrorKind::Crashed,
                message: "The conversion engine stopped unexpectedly.".into(),
                exit_code: None,
                detail: None,
            };
            fail(&store, &counts, &for_panic, notice).await;
        }
    }
}

async fn run_job(store: Arc<JobStore>, engine: Arc<Engine>, counts: OutcomeRecorder, job: Job) {
    run_job_inner(&store, &engine, &counts, &job).await;
    if job.cancel.is_cancelled() {
        store.remove(&job.id);
    }
}

async fn run_job_inner(
    store: &JobStore,
    engine: &Engine,
    counts: &OutcomeRecorder,
    job: &Job,
) {
    if job.cancel.is_cancelled() {
        return;
    }
    if !job.confirmed_opens_in_revit {
        let probe = match engine
            .probe(&store.paths().input_path(job), job.cancel.clone())
            .await
        {
            Ok(p) => p,
            Err(EngineError::Corrupt { detail, incomplete }) => {
                return needs_check(store, counts, job, detail, incomplete).await;
            }
            Err(e) => return finish_error(store, counts, job, e).await,
        };
        if let Some((kind, message)) = check_probe(job, &probe) {
            let notice = FailureNotice {
                kind,
                message: message.into(),
                exit_code: None,
                detail: None,
            };
            return fail(store, counts, job, notice).await;
        }
    }
    convert(store, engine, counts, job).await;
}

/// Why a file the engine read cannot go on to the conversion, if anything.
fn check_probe(job: &Job, probe: &Probe) -> Option<(ErrorKind, &'static str)> {
    if probe.kind != job.kind || probe.year != job.year {
        return Some((
            ErrorKind::Mismatch,
            "The file is not what the browser reported.",
        ));
    }
    if !probe.targets.contains(&job.target) {
        return Some((
            ErrorKind::Refused,
            "This conversion is not supported for this file.",
        ));
    }
    None
}

async fn convert(store: &JobStore, engine: &Engine, counts: &OutcomeRecorder, job: &Job) {
    let paths = store.paths();
    let input = paths.input_path(job);
    let output = paths.output_path(job);
    let log = paths.log_path(job);
    let req = DowngradeRequest {
        input: input.clone(),
        output: output.clone(),
        log,
        target: job.target,
        limit: time_limit(job.size, steps(job)),
    };
    match engine.downgrade(req, job.cancel.clone()).await {
        Ok(dropped) => {
            let size = tokio::fs::metadata(&output).await.map_or(0, |m| m.len());
            if size == 0 {
                let notice = FailureNotice {
                    kind: ErrorKind::Failed,
                    message: "The conversion failed.".into(),
                    exit_code: Some(0),
                    detail: None,
                };
                return fail(store, counts, job, notice).await;
            }
            let file = identify(store, &counts.stats, job).await;
            remove_file(&input);
            if store.registry().finish_done(&job.id, dropped, size) {
                record_success(&counts.stats, job, file).await;
            }
        }
        Err(e) => {
            finish_error(store, counts, job, e).await;
        }
    }
}
