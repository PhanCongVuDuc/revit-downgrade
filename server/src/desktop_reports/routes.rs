//! Axum routes for streaming desktop report intake under `/api/desktop-reports`.

use super::store::{StagedReport, StagedReportInit, random_hex, sha256_hex};
use crate::AppState;
use crate::api::{ApiError, client_ip};
use crate::model::FileKind;
use crate::reports::{
    DeleteByTokenOutcome, DesktopReportSaveRequest, REPORT_DOES_NOT_OPEN, REPORT_FAILED,
};
use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::rejection::JsonRejection;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, post, put};
use http_body_util::BodyExt;
use serde::Deserialize;
use serde_json::json;
use std::net::SocketAddr;
use std::path::PathBuf;
use tokio::io::AsyncWriteExt;

const MAX_NOTE_CHARS: usize = 500;
const MAX_LOG_BYTES: u64 = 16 * 1024 * 1024;

/// Registers the `/api/desktop-reports` endpoints.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/desktop-reports", post(start_upload))
        .route("/api/desktop-reports/{id}/input", put(put_input))
        .route("/api/desktop-reports/{id}/output", put(put_output))
        .route("/api/desktop-reports/{id}/log", put(put_log))
        .route("/api/desktop-reports/{id}/finish", post(finish_upload))
        .route("/api/desktop-reports/{code}", delete(delete_report))
}

#[derive(Deserialize)]
struct StartRequest {
    report_type: String,
    engine_version: String,
    kind: FileKind,
    input_size: u64,
    output_size: Option<u64>,
    year: Option<u16>,
    target: Option<u16>,
    error_kind: Option<String>,
    note: Option<String>,
}

fn validate_start_request(req: StartRequest, max_bytes: u64) -> Result<StagedReportInit, ApiError> {
    if req.report_type != REPORT_FAILED && req.report_type != REPORT_DOES_NOT_OPEN {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "bad_report_type",
            "report_type must be 'failed' or 'does_not_open'.",
        ));
    }
    if req.input_size == 0 || req.input_size > max_bytes {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "file_too_large",
            "The file exceeds the maximum accepted size.",
        ));
    }
    if req.report_type == REPORT_DOES_NOT_OPEN
        && !req.output_size.is_some_and(|sz| sz > 0 && sz <= max_bytes)
    {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "bad_output_size",
            "output_size is required and must be within the size limit for does_not_open reports.",
        ));
    }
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
    Ok(StagedReportInit {
        report_type: req.report_type,
        engine_version: req.engine_version,
        kind: req.kind,
        input_size: req.input_size,
        output_size: req.output_size,
        year: req.year,
        target: req.target,
        error_kind: req.error_kind,
        note,
    })
}

async fn start_upload(
    State(s): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Result<Json<StartRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(req) = body.map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "The request body is not valid.",
        )
    })?;
    let init = validate_start_request(req, s.config.max_bytes)?;
    let ip = client_ip(
        s.config.trust_proxy,
        &s.config.trusted_proxies,
        &headers,
        peer,
    );
    let (upload_id, upload_token) = s.desktop_reports.start_session(init, ip, s.clock.now())?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "upload_id": upload_id,
            "upload_token": upload_token,
        })),
    )
        .into_response())
}

fn authorize_staged(s: &AppState, id: &str, headers: &HeaderMap) -> Result<StagedReport, ApiError> {
    let provided = headers
        .get("x-upload-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    s.desktop_reports.authorize(id, provided).map_err(Into::into)
}

async fn stream_body_to_file(
    mut body: Body,
    dest: PathBuf,
    max_bytes: u64,
) -> Result<u64, ApiError> {
    let mut file = tokio::fs::File::create(&dest).await.map_err(|_| {
        ApiError::new(
            StatusCode::INSUFFICIENT_STORAGE,
            "storage_error",
            "Could not write report part.",
        )
    })?;
    let write_res = write_stream_frames(&mut body, &mut file, max_bytes).await;
    if let Err(err) = write_res {
        drop(file);
        let _ = tokio::fs::remove_file(&dest).await;
        return Err(err);
    }
    file.flush().await.map_err(|_| {
        ApiError::new(
            StatusCode::INSUFFICIENT_STORAGE,
            "storage_error",
            "Could not flush report part.",
        )
    })?;
    write_res
}

async fn write_stream_frames(
    body: &mut Body,
    file: &mut tokio::fs::File,
    max_bytes: u64,
) -> Result<u64, ApiError> {
    let mut written: u64 = 0;
    while let Some(frame_res) = body.frame().await {
        let frame = frame_res.map_err(|_| {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                "stream_error",
                "Upload stream interrupted.",
            )
        })?;
        let Some(chunk) = frame.data_ref() else {
            continue;
        };
        written = written.saturating_add(chunk.len() as u64);
        if written > max_bytes {
            return Err(ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                "Uploaded part exceeds maximum allowed size.",
            ));
        }
        if file.write_all(chunk).await.is_err() {
            return Err(ApiError::new(
                StatusCode::INSUFFICIENT_STORAGE,
                "storage_error",
                "Could not write report part.",
            ));
        }
    }
    Ok(written)
}

async fn put_input(
    State(s): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Result<StatusCode, ApiError> {
    let staged = authorize_staged(&s, &id, &headers)?;
    let dest = staged.dir.join(format!("input.{}", staged.kind.ext()));
    let limit = staged.input_size.min(s.config.max_bytes);
    stream_body_to_file(body, dest, limit).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn put_output(
    State(s): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Result<StatusCode, ApiError> {
    let staged = authorize_staged(&s, &id, &headers)?;
    if staged.report_type != REPORT_DOES_NOT_OPEN {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "unexpected_output",
            "Output file is only accepted for does_not_open reports.",
        ));
    }
    let limit = staged.output_size.unwrap_or(0).min(s.config.max_bytes);
    let dest = staged.dir.join(format!("output.{}", staged.kind.ext()));
    stream_body_to_file(body, dest, limit).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn put_log(
    State(s): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Result<StatusCode, ApiError> {
    let staged = authorize_staged(&s, &id, &headers)?;
    let dest = staged.dir.join("log.jsonl");
    stream_body_to_file(body, dest, MAX_LOG_BYTES).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn verify_staged_files(staged: &StagedReport) -> Result<(PathBuf, PathBuf, PathBuf), ApiError> {
    let ext = staged.kind.ext();
    let input_path = staged.dir.join(format!("input.{ext}"));
    let output_path = staged.dir.join(format!("output.{ext}"));
    let log_path = staged.dir.join("log.jsonl");
    if !tokio::fs::metadata(&input_path)
        .await
        .is_ok_and(|m| m.len() == staged.input_size)
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "size_mismatch",
            "Uploaded input file does not match the declared size.",
        ));
    }
    if staged.report_type == REPORT_DOES_NOT_OPEN {
        let expected = staged.output_size.unwrap_or(0);
        if !tokio::fs::metadata(&output_path)
            .await
            .is_ok_and(|m| m.len() == expected)
        {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "size_mismatch",
                "Uploaded output file does not match the declared size.",
            ));
        }
    }
    Ok((input_path, output_path, log_path))
}

async fn finish_upload(
    State(s): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let staged = authorize_staged(&s, &id, &headers)?;
    let (input_path, output_path, log_path) = verify_staged_files(&staged).await?;
    let delete_token = random_hex(24)?;
    let delete_token_sha256 = sha256_hex(&delete_token);
    let code = commit_staged(&s, staged.clone(), input_path, output_path, log_path, delete_token_sha256).await?;

    s.desktop_reports.remove_session(&id);
    let _ = tokio::fs::remove_dir_all(&staged.dir).await;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "report_code": code,
            "delete_token": delete_token,
        })),
    )
        .into_response())
}

async fn commit_staged(
    s: &AppState,
    staged: StagedReport,
    input_path: PathBuf,
    output_path: PathBuf,
    log_path: PathBuf,
    delete_token_sha256: String,
) -> Result<String, ApiError> {
    let reports = s.reports.clone();
    let stats = s.stats.clone();
    let now = s.clock.now();
    tokio::task::spawn_blocking(move || {
        let _guard = reports.exclusive();
        let spec = DesktopReportSaveRequest {
            report_type: &staged.report_type,
            engine_version: &staged.engine_version,
            kind_ext: staged.kind.ext(),
            year: staged.year,
            target: staged.target,
            error_kind: staged.error_kind.as_deref(),
            note: staged.note.as_deref(),
            input_path: &input_path,
            output_path: (staged.report_type == REPORT_DOES_NOT_OPEN).then_some(output_path.as_path()),
            log_path: log_path.is_file().then_some(log_path.as_path()),
            delete_token_sha256: &delete_token_sha256,
        };
        let code = reports.commit_desktop_report(&spec, now)?;
        reports.retain(&stats, now);
        Ok::<String, std::io::Error>(code)
    })
    .await
    .map_err(|_| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "storage_error",
            "Could not finalize the report.",
        )
    })?
    .map_err(|_| {
        ApiError::new(
            StatusCode::INSUFFICIENT_STORAGE,
            "storage_error",
            "Could not save the report. Try again.",
        )
    })
}

async fn delete_report(
    State(s): State<AppState>,
    Path(code): Path<String>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let token = headers
        .get("x-delete-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if token.is_empty() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Missing delete token.",
        ));
    }
    let provided_hash = sha256_hex(token);
    let reports = s.reports.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        reports.remove_with_delete_token(&code, &provided_hash)
    })
    .await
    .map_err(|_| report_delete_failed())?
    .map_err(|_| report_delete_failed())?;

    match outcome {
        DeleteByTokenOutcome::Deleted => Ok(StatusCode::NO_CONTENT),
        DeleteByTokenOutcome::NotFound => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "Report not found.",
        )),
        DeleteByTokenOutcome::Forbidden => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Invalid delete token.",
        )),
    }
}

fn report_delete_failed() -> ApiError {
    ApiError::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "report_delete_failed",
        "The report could not be deleted.",
    )
}
