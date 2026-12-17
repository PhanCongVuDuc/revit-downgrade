//! HTTP handlers for report deletion and "does not open" report workflows on web jobs.

use super::ApiError;
use super::dto::{
    MAX_NOTE_CHARS, OpenReportRequest, client_ip, expired, load_job, no_store, not_found,
};
use crate::AppState;
use crate::jobs::{Job, JobId, OpenReport, OpenReportStart, ReportClaim, ReportKind};
use crate::model::JobState;
use crate::reports::UnopenableReportSaveRequest;
use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::json;
use std::net::SocketAddr;
use std::path::PathBuf;

/// Deletes the report this job's failure made.
pub(crate) async fn delete_report(
    State(s): State<AppState>,
    Path(raw): Path<String>,
) -> Result<StatusCode, ApiError> {
    let job = load_job(&s, &raw)?;
    if job.state == JobState::Expired {
        return Err(expired());
    }
    if !job.report_owned {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "not_report_owner",
            "This job did not make that report.",
        ));
    }
    remove_report(&s, &job).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Removes the job's report and stops tracking it.
pub(crate) async fn remove_report(s: &AppState, job: &Job) -> Result<(), ApiError> {
    let Some(code) = job.report_code.clone().filter(|_| !job.report_deleted) else {
        return Ok(());
    };
    let (reports, stats) = (s.reports.clone(), s.stats.clone());
    let removed = tokio::task::spawn_blocking(move || {
        if reports.has_fixed_marker(&code) {
            stats.mark_fixed(&code);
        }
        reports.remove(&code)?;
        stats.forget_report(&code);
        Ok::<(), std::io::Error>(())
    })
    .await
    .unwrap_or_else(|_| Err(std::io::Error::other("report task panicked")));
    if let Err(e) = removed {
        tracing::warn!(job_id = %job.id, error = ?e.kind(), "could not delete a report");
        return Err(ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "report_delete_failed",
            "The file could not be deleted.",
        ));
    }
    s.store.reports().set_report_deleted(&job.id);
    Ok(())
}

/// Opens the upload of the original for a "does not open" report on a done job, or resumes it.
pub(crate) async fn open_report_start(
    State(s): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(raw): Path<String>,
    body: Result<Json<serde_json::Value>, JsonRejection>,
) -> Response {
    no_store(start_open_report(&s, peer, &headers, &raw, body))
}

fn start_open_report(
    s: &AppState,
    peer: SocketAddr,
    headers: &HeaderMap,
    raw: &str,
    body: Result<Json<serde_json::Value>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Ok(Json(value)) = body else {
        return Err(consent_required());
    };
    if value.get("consent") != Some(&serde_json::Value::Bool(true)) {
        return Err(consent_required());
    }
    let req: OpenReportRequest = serde_json::from_value(value).map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "The request body is not valid.",
        )
    })?;
    let note = req
        .note
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string);
    if note
        .as_ref()
        .is_some_and(|n| n.chars().count() > MAX_NOTE_CHARS)
    {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "note_too_long",
            "The note must be 500 characters or fewer.",
        ));
    }
    let id: JobId = raw.parse().map_err(|_| not_found())?;
    let ip = client_ip(
        s.config.trust_proxy,
        &s.config.trusted_proxies,
        headers,
        peer,
    );
    let status = match s.store.uploads().open_report_start(&id, req.size, note, ip)? {
        OpenReportStart::Opened => StatusCode::CREATED,
        OpenReportStart::Resumed => StatusCode::OK,
    };
    let body = json!({ "upload_url": format!("/api/jobs/{id}/open-report/upload") });
    Ok((status, Json(body)).into_response())
}

/// Finalizes a "does not open" report once the original file upload has completed.
pub(crate) async fn open_report_finish(
    State(s): State<AppState>,
    Path(raw): Path<String>,
) -> Response {
    no_store(finish_open_report(&s, &raw).await)
}

async fn finish_open_report(s: &AppState, raw: &str) -> Result<Response, ApiError> {
    let (job, open, report_input) = claim_and_verify_open_report(s, raw).await?;
    let code = persist_unopenable_report(s, &job, &open, report_input).await?;
    log_open_report_saved(&job);
    record_open_report_code(s, &job.id, &code);
    Ok((StatusCode::CREATED, Json(json!({ "report_code": code }))).into_response())
}

fn log_open_report_saved(job: &Job) {
    tracing::info!(
        job_id = %job.id,
        size_mib = job.size.div_ceil(1 << 20),
        "does-not-open report saved"
    );
}

fn record_open_report_code(s: &AppState, id: &JobId, code: &str) {
    if !s.store.reports().set_report_code(id, code.to_string()) {
        tracing::warn!("report written for a job that no longer exists");
    }
}

async fn claim_and_verify_open_report(
    s: &AppState,
    raw: &str,
) -> Result<(Job, OpenReport, PathBuf), ApiError> {
    let job = load_job(s, raw)?;
    if job.state == JobState::Expired {
        return Err(expired());
    }
    if job.report_code.is_some() || job.reporting {
        return Err(already_reported());
    }
    let Some(open) = &job.open_report else {
        return Err(not_found());
    };
    if open.received != job.size {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "upload_incomplete",
            "The file has not fully arrived yet.",
        ));
    }
    let job = claim_does_not_open(s, &job.id)?;
    let Some(open) = job.open_report.clone() else {
        s.store.reports().release_report(&job.id);
        return Err(not_found());
    };
    let report_input = s.store.paths().report_input_path(&job);
    match tokio::fs::metadata(&report_input).await {
        Ok(m) if m.len() == job.size => Ok((job, open, report_input)),
        Ok(_) => {
            let mismatch = ApiError::new(
                StatusCode::CONFLICT,
                "size_mismatch",
                "This is not the original file of this conversion.",
            );
            Err(abandon_open_report(s, &job, mismatch).await)
        }
        Err(e) => {
            tracing::warn!(job_id = %job.id, error = ?e.kind(), "report upload could not be read");
            Err(abandon_open_report(s, &job, storage_error()).await)
        }
    }
}

fn claim_does_not_open(s: &AppState, id: &JobId) -> Result<Job, ApiError> {
    match s.store.reports().claim_report(id, ReportKind::DoesNotOpen) {
        ReportClaim::Claimed(job) => Ok(*job),
        ReportClaim::NotFound => Err(not_found()),
        ReportClaim::Expired => Err(expired()),
        ReportClaim::AlreadyReported => Err(already_reported()),
        ReportClaim::NotFailed | ReportClaim::NotDone => Err(ApiError::new(
            StatusCode::CONFLICT,
            "not_done",
            "Only a finished conversion can be reported as not opening.",
        )),
    }
}

async fn persist_unopenable_report(
    s: &AppState,
    job: &Job,
    open: &OpenReport,
    report_input: PathBuf,
) -> Result<String, ApiError> {
    let paths = s.store.paths();
    let (output, log) = (paths.output_path(job), paths.log_path(job));
    let (reports, stats, version, now) = (
        s.reports.clone(),
        s.stats.clone(),
        s.engine_version.clone(),
        s.clock.now(),
    );
    let job_clone = job.clone();
    let note = open.note.clone();
    let made = tokio::task::spawn_blocking(move || {
        let done_at = job_clone.finished_at.unwrap_or(now);
        let made = reports.create_unopenable(&UnopenableReportSaveRequest {
            job: &job_clone,
            report_input: &report_input,
            output_path: &output,
            log_path: &log,
            note: note.as_deref(),
            engine_version: &version,
            done_at,
            now,
        });
        if let Ok(code) = &made {
            stats.record_unopenable(job_clone.file_id.as_deref(), job_clone.target, code);
            reports.retain(&stats, now);
        }
        made
    })
    .await
    .unwrap_or_else(|_| Err(std::io::Error::other("report task panicked")));
    match made {
        Ok(code) => Ok(code),
        Err(e) => {
            tracing::warn!(job_id = %job.id, error = ?e.kind(), "does-not-open report could not be saved");
            Err(abandon_open_report(s, job, storage_error()).await)
        }
    }
}

/// Releases the report claim after a failed finish and closes the upload if the file is not intact.
async fn abandon_open_report(s: &AppState, job: &Job, alive_error: ApiError) -> ApiError {
    let intact = tokio::fs::metadata(s.store.paths().report_input_path(job))
        .await
        .is_ok_and(|m| m.len() == job.size);
    if !intact {
        s.store.uploads().open_report_close(&job.id);
    }
    s.store.reports().release_report(&job.id);
    match s.store.get(&job.id) {
        None => not_found(),
        Some(j) if j.state == JobState::Expired => expired(),
        Some(_) => alive_error,
    }
}

fn consent_required() -> ApiError {
    ApiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        "consent_required",
        "Sending a report needs your consent.",
    )
}

fn already_reported() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "already_reported",
        "This conversion was already reported.",
    )
}

fn storage_error() -> ApiError {
    ApiError::new(
        StatusCode::INSUFFICIENT_STORAGE,
        "storage_error",
        "Could not save the report. Try again.",
    )
}
