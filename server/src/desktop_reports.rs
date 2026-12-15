//! Streaming desktop report intake under `/api/desktop-reports`.
//!
//! Desktop clients upload error reports (`failed` or `does_not_open`) in three steps:
//! 1. `POST /api/desktop-reports` — validate metadata and reserve a staging directory.
//! 2. `PUT /api/desktop-reports/{id}/input|output|log` — stream file bytes directly to disk.
//! 3. `POST /api/desktop-reports/{id}/finish` — commit atomically into the shared `Reports` store
//!    and return a report code plus a one-time `delete_token`.
//! 4. `DELETE /api/desktop-reports/{code}` — delete the report using `X-Delete-Token`.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Mutex;

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::rejection::JsonRejection;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, post, put};
use chrono::{DateTime, Duration, Utc};
use http_body_util::BodyExt;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::AppState;
use crate::api::client_ip;
use crate::model::{ApiError, FileKind};
use crate::reports::{
    DeleteByTokenOutcome, DesktopReportInput, REPORT_DOES_NOT_OPEN, REPORT_FAILED,
};

const MAX_NOTE_CHARS: usize = 500;
const MAX_LOG_BYTES: u64 = 16 * 1024 * 1024;
const STAGING_TTL_HOURS: i64 = 1;
const RATE_LIMIT_WINDOW_HOURS: i64 = 1;
const RATE_LIMIT_MAX_PER_IP: usize = 20;

#[derive(Debug, Clone)]
struct StagedReport {
    upload_token: String,
    report_type: String,
    engine_version: String,
    kind: FileKind,
    input_size: u64,
    output_size: Option<u64>,
    year: Option<u16>,
    target: Option<u16>,
    error_kind: Option<String>,
    note: Option<String>,
    created_at: DateTime<Utc>,
    dir: PathBuf,
}

#[derive(Debug)]
pub struct DesktopReportStore {
    staging_root: PathBuf,
    rate_limit_max: usize,
    inner: Mutex<StoreInner>,
}

#[derive(Debug, Default)]
struct StoreInner {
    uploads: HashMap<String, StagedReport>,
    ip_history: HashMap<IpAddr, VecDeque<DateTime<Utc>>>,
}

impl DesktopReportStore {
    pub fn new(staging_root: PathBuf) -> Self {
        Self::with_rate_limit(staging_root, RATE_LIMIT_MAX_PER_IP)
    }

    pub fn with_rate_limit(staging_root: PathBuf, rate_limit_max: usize) -> Self {
        Self {
            staging_root,
            rate_limit_max,
            inner: Mutex::new(StoreInner::default()),
        }
    }

    /// Removes abandoned staging uploads older than one hour.
    pub fn prune_stale(&self, now: DateTime<Utc>) {
        let cutoff = now - Duration::hours(STAGING_TTL_HOURS);
        let stale_dirs: Vec<PathBuf> = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let mut removed = Vec::new();
            inner.uploads.retain(|_, v| {
                if v.created_at < cutoff {
                    removed.push(v.dir.clone());
                    false
                } else {
                    true
                }
            });
            let rl_cutoff = now - Duration::hours(RATE_LIMIT_WINDOW_HOURS);
            inner.ip_history.retain(|_, q| {
                while q.front().is_some_and(|t| *t < rl_cutoff) {
                    q.pop_front();
                }
                !q.is_empty()
            });
            removed
        };
        for dir in stale_dirs {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    fn check_rate_limit(
        inner: &mut StoreInner,
        ip: IpAddr,
        now: DateTime<Utc>,
        max_per_window: usize,
    ) -> bool {
        let cutoff = now - Duration::hours(RATE_LIMIT_WINDOW_HOURS);
        let queue = inner.ip_history.entry(ip).or_default();
        while queue.front().is_some_and(|t| *t < cutoff) {
            queue.pop_front();
        }
        if queue.len() >= max_per_window {
            return false;
        }
        queue.push_back(now);
        true
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/desktop-reports", post(start_upload))
        .route("/api/desktop-reports/{id}/input", put(put_input))
        .route("/api/desktop-reports/{id}/output", put(put_output))
        .route("/api/desktop-reports/{id}/log", put(put_log))
        .route("/api/desktop-reports/{id}/finish", post(finish_upload))
        .route("/api/desktop-reports/{code}", delete(delete_report))
}

fn random_hex(bytes: usize) -> Result<String, ApiError> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).map_err(|_| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "rng_error",
            "Could not generate upload credentials.",
        )
    })?;
    Ok(hex_encode(&buf))
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex_encode(&hasher.finalize())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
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

    if req.report_type != REPORT_FAILED && req.report_type != REPORT_DOES_NOT_OPEN {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "bad_report_type",
            "report_type must be 'failed' or 'does_not_open'.",
        ));
    }

    if req.input_size == 0 || req.input_size > s.config.max_bytes {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "file_too_large",
            "The file exceeds the maximum accepted size.",
        ));
    }

    if req.report_type == REPORT_DOES_NOT_OPEN {
        match req.output_size {
            Some(sz) if sz > 0 && sz <= s.config.max_bytes => {}
            _ => {
                return Err(ApiError::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "bad_output_size",
                    "output_size is required and must be within the size limit for does_not_open reports.",
                ));
            }
        }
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

    let ip = client_ip(
        s.config.trust_proxy,
        &s.config.trusted_proxies,
        &headers,
        peer,
    );
    let now = s.clock.now();
    let upload_id = random_hex(16)?;
    let upload_token = random_hex(24)?;
    let dir = s.desktop_reports.staging_root.join(&upload_id);

    {
        let mut inner = s
            .desktop_reports
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !DesktopReportStore::check_rate_limit(
            &mut inner,
            ip,
            now,
            s.desktop_reports.rate_limit_max,
        ) {
            return Err(ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                "Too many reports submitted recently. Please try again later.",
            ));
        }
        std::fs::create_dir_all(&dir).map_err(|_| {
            ApiError::new(
                StatusCode::INSUFFICIENT_STORAGE,
                "storage_error",
                "Could not prepare report storage.",
            )
        })?;
        inner.uploads.insert(
            upload_id.clone(),
            StagedReport {
                upload_token: upload_token.clone(),
                report_type: req.report_type,
                engine_version: req.engine_version,
                kind: req.kind,
                input_size: req.input_size,
                output_size: req.output_size,
                year: req.year,
                target: req.target,
                error_kind: req.error_kind,
                note,
                created_at: now,
                dir,
            },
        );
    }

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
    let inner = s
        .desktop_reports
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let Some(staged) = inner.uploads.get(id) else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "Upload session not found.",
        ));
    };
    let provided = headers
        .get("x-upload-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !constant_time_eq(staged.upload_token.as_bytes(), provided.as_bytes()) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Invalid upload token.",
        ));
    }
    Ok(staged.clone())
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

    let mut written: u64 = 0;
    while let Some(frame_res) = body.frame().await {
        let frame = match frame_res {
            Ok(f) => f,
            Err(_) => {
                drop(file);
                let _ = tokio::fs::remove_file(&dest).await;
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "stream_error",
                    "Upload stream interrupted.",
                ));
            }
        };
        if let Some(chunk) = frame.data_ref() {
            written = written.saturating_add(chunk.len() as u64);
            if written > max_bytes {
                drop(file);
                let _ = tokio::fs::remove_file(&dest).await;
                return Err(ApiError::new(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "payload_too_large",
                    "Uploaded part exceeds maximum allowed size.",
                ));
            }
            if file.write_all(chunk).await.is_err() {
                drop(file);
                let _ = tokio::fs::remove_file(&dest).await;
                return Err(ApiError::new(
                    StatusCode::INSUFFICIENT_STORAGE,
                    "storage_error",
                    "Could not write report part.",
                ));
            }
        }
    }

    file.flush().await.map_err(|_| {
        ApiError::new(
            StatusCode::INSUFFICIENT_STORAGE,
            "storage_error",
            "Could not flush report part.",
        )
    })?;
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

async fn finish_upload(
    State(s): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let staged = authorize_staged(&s, &id, &headers)?;
    let ext = staged.kind.ext();
    let input_path = staged.dir.join(format!("input.{ext}"));
    let output_path = staged.dir.join(format!("output.{ext}"));
    let log_path = staged.dir.join("log.jsonl");

    match tokio::fs::metadata(&input_path).await {
        Ok(m) if m.len() == staged.input_size => {}
        _ => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "size_mismatch",
                "Uploaded input file does not match the declared size.",
            ));
        }
    }

    if staged.report_type == REPORT_DOES_NOT_OPEN {
        let expected = staged.output_size.unwrap_or(0);
        match tokio::fs::metadata(&output_path).await {
            Ok(m) if m.len() == expected => {}
            _ => {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "size_mismatch",
                    "Uploaded output file does not match the declared size.",
                ));
            }
        }
    }

    let delete_token = random_hex(24)?;
    let delete_token_sha256 = sha256_hex(&delete_token);

    let reports = s.reports.clone();
    let stats = s.stats.clone();
    let now = s.clock.now();
    let staged_clone = staged.clone();
    let hash_clone = delete_token_sha256.clone();

    let code = tokio::task::spawn_blocking(move || {
        let _guard = reports.exclusive();
        let spec = DesktopReportInput {
            report_type: &staged_clone.report_type,
            engine_version: &staged_clone.engine_version,
            kind_ext: staged_clone.kind.ext(),
            year: staged_clone.year,
            target: staged_clone.target,
            error_kind: staged_clone.error_kind.as_deref(),
            note: staged_clone.note.as_deref(),
            input_path: &input_path,
            output_path: if staged_clone.report_type == REPORT_DOES_NOT_OPEN {
                Some(output_path.as_path())
            } else {
                None
            },
            log_path: if log_path.is_file() {
                Some(log_path.as_path())
            } else {
                None
            },
            delete_token_sha256: &hash_clone,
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
    })?;

    {
        let mut inner = s
            .desktop_reports
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        inner.uploads.remove(&id);
    }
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
    .map_err(|_| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "report_delete_failed",
            "The report could not be deleted.",
        )
    })?
    .map_err(|_| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "report_delete_failed",
            "The report could not be deleted.",
        )
    })?;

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
