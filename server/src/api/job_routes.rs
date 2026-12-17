//! HTTP handlers for job creation, status polling, downloads, confirmation, and deletion.

use super::ApiError;
use super::dto::{
    ConfirmRequest, CreateRequest, ErrorOut, JobOut, MAX_NAME_CHARS, NO_STORE, ResultOut,
    client_ip, content_disposition, done_job, download_name, expired, load_job, not_found,
};
use super::report_routes::remove_report;
use crate::AppState;
use crate::jobs::{CancelOutcome, JobId, NewJob};
use crate::model::{DroppedElement, JobState};
use axum::Json;
use axum::body::Body;
use axum::extract::rejection::JsonRejection;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::SecondsFormat;
use serde_json::json;
use std::net::SocketAddr;
use tokio_util::io::ReaderStream;

pub(crate) async fn create_job(
    State(s): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Result<Json<CreateRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(req) = body.map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "The request body is not valid.",
        )
    })?;
    let chars = req.name.chars().count();
    if chars == 0 || chars > MAX_NAME_CHARS {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "bad_name",
            "The file name must be 1 to 255 characters.",
        ));
    }
    if req.size == 0 {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "bad_size",
            "The file is empty.",
        ));
    }
    let ip = client_ip(
        s.config.trust_proxy,
        &s.config.trusted_proxies,
        &headers,
        peer,
    );
    let job = s.store.create(
        NewJob {
            name: req.name,
            size: req.size,
            kind: req.kind,
            year: req.year,
            target: req.target,
        },
        ip,
        &s.pairs,
    )?;
    let body = json!({
        "job_id": job.id.to_string(),
        "upload_url": format!("/api/uploads/{}", job.id),
    });
    Ok((StatusCode::CREATED, Json(body)).into_response())
}

pub(crate) async fn get_job(
    State(s): State<AppState>,
    Path(raw): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let job = load_job(&s, &raw)?;
    if job.state == JobState::Expired {
        return Err(expired());
    }
    let position = match job.state {
        JobState::Queued | JobState::Running => s.store.registry().position(&job.id),
        _ => None,
    };
    let elapsed_s = job.started_at.map_or(0, |start| {
        let end = job.finished_at.unwrap_or_else(|| s.clock.now());
        (end - start).num_seconds().max(0)
    });
    let steps = u32::from(job.year.saturating_sub(job.target));
    let result = if job.state == JobState::Done {
        let size = tokio::fs::metadata(s.store.paths().output_path(&job))
            .await
            .map_or(0, |m| m.len());
        Some(ResultOut {
            file_name: download_name(&job),
            size,
            dropped_count: job.dropped.len(),
        })
    } else {
        None
    };
    Ok((
        [(header::CACHE_CONTROL, NO_STORE)],
        Json(JobOut {
            state: job.state,
            position,
            elapsed_s,
            estimate_s: s.store.estimate(job.size, steps).as_secs(),
            expires_at: job
                .expires_at
                .map(|t| t.to_rfc3339_opts(SecondsFormat::Secs, true)),
            error: job.error.map(|e| ErrorOut {
                kind: e.kind,
                message: e.message,
            }),
            result,
            report_code: job.report_code.clone(),
            report_owned: job.report_owned,
            report_deleted: job.report_deleted,
            already_reported: job.already_reported,
            incomplete: job.state == JobState::NeedsCheck && job.incomplete,
            confirmed_opens_in_revit: job.confirmed_opens_in_revit,
            name: job.name.clone(),
            size: job.size,
            kind: job.kind,
            year: job.year,
            target: job.target,
        }),
    ))
}

pub(crate) async fn download_file(
    State(s): State<AppState>,
    Path(raw): Path<String>,
) -> Result<Response, ApiError> {
    let job = done_job(&s, &raw)?;
    let file = tokio::fs::File::open(s.store.paths().output_path(&job))
        .await
        .map_err(|_| expired())?;
    let len = file.metadata().await.map_err(|_| expired())?.len();
    let mut resp = Response::new(Body::from_stream(ReaderStream::new(file)));
    let disposition = HeaderValue::from_str(&content_disposition(&download_name(&job)))
        .unwrap_or_else(|_| HeaderValue::from_static("attachment"));
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(NO_STORE));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::CONTENT_DISPOSITION, disposition);
    Ok(resp)
}

pub(crate) async fn dropped(
    State(s): State<AppState>,
    Path(raw): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let dropped: Vec<DroppedElement> = done_job(&s, &raw)?.dropped;
    Ok(([(header::CACHE_CONTROL, NO_STORE)], Json(dropped)))
}

/// The user checked a file the first check could not read and says it opens in Revit: it is
/// converted anyway, and from then on handled as any other conversion.
pub(crate) async fn confirm_job(
    State(s): State<AppState>,
    Path(raw): Path<String>,
    body: Result<Json<ConfirmRequest>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    let id: JobId = raw.parse().map_err(|_| not_found())?;
    match body {
        Ok(Json(ConfirmRequest {
            opens_in_revit: true,
        })) => {}
        _ => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "Confirm that the file opens in Revit.",
            ));
        }
    }
    s.store.registry().confirm(&id)?;
    tracing::info!(job_id = %id, "file confirmed as opening in Revit");
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn delete_job(
    State(s): State<AppState>,
    Path(raw): Path<String>,
) -> Result<StatusCode, ApiError> {
    let id: JobId = raw.parse().map_err(|_| not_found())?;
    if let Some(job) = s.store.get(&id)
        && job.state == JobState::Failed
        && job.report_owned
    {
        remove_report(&s, &job).await?;
    }
    match s.store.cancel(&id) {
        CancelOutcome::NotFound => return Err(not_found()),
        CancelOutcome::WasRunning => {}
        CancelOutcome::Other => s.store.remove(&id),
    }
    Ok(StatusCode::NO_CONTENT)
}
