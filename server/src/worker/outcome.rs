//! Outcome recording, failure report retention, and error logging for worker jobs.

use crate::engine::{EngineError, public_message};
use crate::errors::{ErrorLine, ErrorLog, clean_message};
use crate::jobs::{Job, JobStore};
use crate::model::ErrorKind;
use crate::reports::{ReportSaveRequest, Reports};
use crate::stats::Stats;
use chrono::SubsecRound;
use std::path::Path;
use std::sync::Arc;

const MIB: u64 = 1 << 20;
/// `kind` of an error log line for a file the first check could not read (no conversion ran).
pub const NEEDS_CHECK_KIND: &str = "needs_check";

/// Shared collaborators used to record outcomes of finished or failed jobs.
#[derive(Clone)]
pub(crate) struct OutcomeRecorder {
    pub(crate) stats: Arc<Stats>,
    pub(crate) reports: Arc<Reports>,
    pub(crate) errors: Arc<ErrorLog>,
    pub(crate) engine_version: Arc<String>,
}

/// Value object describing a job failure to record and report.
pub(crate) struct FailureNotice {
    pub(crate) kind: ErrorKind,
    pub(crate) message: String,
    pub(crate) exit_code: Option<i32>,
    pub(crate) detail: Option<String>,
}

/// Where a failed job's file ended up.
#[derive(Default)]
struct Kept {
    code: Option<String>,
    owned: bool,
}

pub(crate) fn steps(job: &Job) -> u32 {
    u32::from(job.year.saturating_sub(job.target))
}

/// The first check could not read the file: moves the job to `NeedsCheck` and logs `needs_check`.
pub(crate) async fn needs_check(
    store: &JobStore,
    counts: &OutcomeRecorder,
    job: &Job,
    detail: String,
    incomplete: bool,
) {
    if !store.registry().is_running(&job.id) {
        return;
    }
    let detail = Some(detail).filter(|d| !d.is_empty());
    write_error_line(
        store,
        counts,
        job,
        NEEDS_CHECK_KIND,
        Some(4),
        detail,
        None,
    )
    .await;
    tracing::info!(
        job_id = %job.id,
        incomplete,
        size_mib = job.size.div_ceil(MIB),
        "file needs a check before converting"
    );
    store.registry().finish_needs_check(&job.id, incomplete);
}

pub(crate) async fn finish_error(
    store: &JobStore,
    counts: &OutcomeRecorder,
    job: &Job,
    e: EngineError,
) {
    let Some(kind) = e.kind() else {
        store.remove(&job.id);
        return;
    };
    let exit_code = e.exit_code();
    let detail = e.detail();
    let message = match e {
        EngineError::Refused(m) => public_message(&m, store.data_dir()),
        EngineError::Corrupt { .. } => "The file could not be read.".into(),
        EngineError::Crashed(..) => "The conversion engine stopped unexpectedly.".into(),
        EngineError::TimedOut => "The conversion took too long and was stopped.".into(),
        _ => "The conversion failed.".into(),
    };
    let notice = FailureNotice {
        kind,
        message,
        exit_code,
        detail,
    };
    fail(store, counts, job, notice).await;
}

/// Shared failure exit: drops any partial output, keeps the file in a report, writes the error log,
/// and marks the job failed.
pub(crate) async fn fail(
    store: &JobStore,
    counts: &OutcomeRecorder,
    job: &Job,
    notice: FailureNotice,
) {
    remove_file(&store.paths().output_path(job));
    let conversion_failed = !matches!(notice.kind, ErrorKind::Refused | ErrorKind::Mismatch);
    let file = if conversion_failed {
        identify(store, &counts.stats, job).await
    } else {
        None
    };
    if !store.registry().is_running(&job.id) {
        return;
    }
    let kept = record_failure_outcome(store, counts, job, &notice, conversion_failed, file).await;
    log_conversion_failed(job, &notice, &kept);
    attach_report_flags(store, &job.id, &kept);
    if !store
        .registry()
        .finish(&job.id, Err((notice.kind, notice.message)))
        && kept.owned
    {
        discard_report(counts, job, kept.code).await;
    }
}

async fn record_failure_outcome(
    store: &JobStore,
    counts: &OutcomeRecorder,
    job: &Job,
    notice: &FailureNotice,
    conversion_failed: bool,
    file: Option<String>,
) -> Kept {
    if !conversion_failed {
        let (stats, ip) = (counts.stats.clone(), job.ip);
        run_blocking(job, move || stats.record_rejected(ip)).await;
        return Kept::default();
    }
    let kept = keep_file(store, counts, job, notice.kind, file).await;
    write_error_line(
        store,
        counts,
        job,
        notice.kind.as_str(),
        notice.exit_code,
        notice.detail.clone(),
        kept.code.clone(),
    )
    .await;
    kept
}

fn log_conversion_failed(job: &Job, notice: &FailureNotice, kept: &Kept) {
    tracing::warn!(
        job_id = %job.id,
        kind = notice.kind.as_str(),
        exit_code = notice.exit_code,
        size_mib = job.size.div_ceil(MIB),
        steps = steps(job),
        report = kept.code.as_deref(),
        "conversion failed"
    );
}

fn attach_report_flags(store: &JobStore, id: &crate::jobs::JobId, kept: &Kept) {
    let Some(code) = &kept.code else { return };
    let reports_coord = store.reports();
    reports_coord.set_report_code(id, code.clone());
    if kept.owned {
        reports_coord.set_report_owned(id);
    } else {
        reports_coord.set_already_reported(id);
    }
}

/// Counts a failed conversion and keeps its file, unless a report made under this engine build
/// already holds it.
async fn keep_file(
    store: &JobStore,
    counts: &OutcomeRecorder,
    job: &Job,
    kind: ErrorKind,
    file: Option<String>,
) -> Kept {
    let (stats, reports) = (counts.stats.clone(), counts.reports.clone());
    let version = counts.engine_version.clone();
    let paths = store.paths();
    let (input, log, now) = (paths.input_path(job), paths.log_path(job), store.now());
    let owner = job.clone();
    let keep = move || {
        let ctx = LockedKeepInput {
            stats: &stats,
            reports: &reports,
            owner: &owner,
            input: &input,
            log: &log,
            version: &version,
            kind,
            file: file.as_deref(),
            now,
        };
        let kept = keep_file_under_guard(&ctx);
        if kept.owned {
            reports.retain(&stats, now);
        }
        kept
    };
    run_blocking(job, keep).await.unwrap_or_default()
}

struct LockedKeepInput<'a> {
    stats: &'a Stats,
    reports: &'a Reports,
    owner: &'a Job,
    input: &'a Path,
    log: &'a Path,
    version: &'a str,
    kind: ErrorKind,
    file: Option<&'a str>,
    now: chrono::DateTime<chrono::Utc>,
}

fn keep_file_under_guard(ctx: &LockedKeepInput<'_>) -> Kept {
    let _creating = ctx.reports.exclusive();
    mark_any_fixed_report(ctx);
    if let Some(code) = ctx.file.and_then(|f| ctx.reports.holding(ctx.stats, f)) {
        ctx.stats
            .record_failure(ctx.owner.ip, ctx.file, ctx.owner.target);
        return Kept {
            code: Some(code),
            owned: false,
        };
    }
    create_replacement_report(ctx)
}

fn mark_any_fixed_report(ctx: &LockedKeepInput<'_>) {
    let open = ctx
        .file
        .map_or_else(Vec::new, |f| ctx.stats.open_reports_of(f));
    if let Some(marked) = open.iter().find(|code| ctx.reports.has_fixed_marker(code)) {
        ctx.stats.mark_fixed(marked);
    }
}

fn create_replacement_report(ctx: &LockedKeepInput<'_>) -> Kept {
    let replaced = ctx
        .file
        .map_or_else(Vec::new, |f| ctx.stats.open_reports_of(f));
    let req = ReportSaveRequest {
        job: ctx.owner,
        input_path: ctx.input,
        log_path: ctx.log,
        engine_version: ctx.version,
        kind: ctx.kind,
        now: ctx.now,
    };
    match ctx.reports.create(&req) {
        Ok(code) => {
            ctx.stats.record_failure_kept(
                ctx.owner.ip,
                ctx.file,
                ctx.owner.target,
                &code,
                &replaced,
            );
            remove_replaced_reports(ctx.reports, &replaced);
            Kept {
                code: Some(code),
                owned: true,
            }
        }
        Err(e) => {
            tracing::warn!(job_id = %ctx.owner.id, error = ?e.kind(), "could not keep a failed file");
            ctx.stats
                .record_failure(ctx.owner.ip, ctx.file, ctx.owner.target);
            Kept::default()
        }
    }
}

fn remove_replaced_reports(reports: &Reports, replaced: &[String]) {
    for old in replaced {
        if let Err(e) = reports.remove(old) {
            tracing::warn!(error = ?e.kind(), "could not remove a replaced report");
        }
    }
}

async fn write_error_line(
    store: &JobStore,
    counts: &OutcomeRecorder,
    job: &Job,
    kind: &str,
    exit_code: Option<i32>,
    detail: Option<String>,
    report: Option<String>,
) {
    let message = detail.map(|d| clean_message(&d, store.data_dir(), &job.name));
    let line = ErrorLine {
        at: store.now().trunc_subsecs(0),
        report,
        kind: kind.to_string(),
        message,
        exit_code,
        engine_version: counts.engine_version.to_string(),
        engine_build: counts.stats.engine_build().to_string(),
        file_kind: job.kind.ext().to_string(),
        year: job.year,
        target: job.target,
        confirmed_opens_in_revit: job.confirmed_opens_in_revit,
    };
    let errors = counts.errors.clone();
    run_blocking(job, move || errors.append(&line)).await;
}

async fn discard_report(counts: &OutcomeRecorder, job: &Job, code: Option<String>) {
    let Some(code) = code else { return };
    let (stats, reports) = (counts.stats.clone(), counts.reports.clone());
    run_blocking(job, move || match reports.remove(&code) {
        Ok(()) => stats.forget_report(&code),
        Err(e) => tracing::warn!(error = ?e.kind(), "could not remove a report"),
    })
    .await;
}

/// Computes and stores the keyed hash of a job's input file on a blocking thread.
pub(crate) async fn identify(store: &JobStore, stats: &Arc<Stats>, job: &Job) -> Option<String> {
    let (stats, input) = (stats.clone(), store.paths().input_path(job));
    let id = match tokio::task::spawn_blocking(move || stats.file_id(&input)).await {
        Ok(Ok(id)) => id,
        Ok(Err(e)) => log_identify_io_error(&job.id, e.kind()),
        Err(e) => log_identify_join_error(&job.id, e),
    };
    store.registry().set_file_id(&job.id, id.clone());
    id
}

fn log_identify_io_error(job_id: &crate::jobs::JobId, kind: std::io::ErrorKind) -> Option<String> {
    tracing::warn!(%job_id, error = ?kind, "could not identify a file");
    None
}

fn log_identify_join_error(
    job_id: &crate::jobs::JobId,
    err: tokio::task::JoinError,
) -> Option<String> {
    tracing::warn!(%job_id, error = %err, "could not identify a file");
    None
}

pub(crate) async fn record_success(stats: &Arc<Stats>, job: &Job, file: Option<String>) {
    let (stats, ip, target) = (stats.clone(), job.ip, job.target);
    run_blocking(job, move || {
        stats.record_success(ip, file.as_deref(), target);
    })
    .await;
}

async fn run_blocking<T: Send + 'static>(
    job: &Job,
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    match tokio::task::spawn_blocking(f).await {
        Ok(value) => Some(value),
        Err(e) => {
            tracing::warn!(job_id = %job.id, error = %e, "could not count a finished conversion");
            None
        }
    }
}

/// Deletes a file; a missing file is fine, other errors are logged by kind only.
pub(crate) fn remove_file(path: &Path) {
    if let Err(e) = std::fs::remove_file(path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(error = ?e.kind(), "could not delete a job file");
    }
}
