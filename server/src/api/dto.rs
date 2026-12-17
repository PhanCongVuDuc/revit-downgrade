//! Shared DTOs, client IP resolution, and Content-Disposition encoding for the JSON API.

use super::ApiError;
use crate::AppState;
use crate::config::IpCidr;
use crate::jobs::{Job, JobId};
use crate::model::{ErrorKind, FileKind, JobState};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, SocketAddr};

pub(crate) const MAX_NAME_CHARS: usize = 255;
pub(crate) const MAX_NOTE_CHARS: usize = 500;
pub(crate) const NO_STORE: &str = "no-store";
/// The public totals may be up to a minute old in browsers and proxies.
pub(crate) const STATS_CACHE: &str = "public, max-age=60";

#[derive(Deserialize)]
pub(crate) struct CreateRequest {
    pub(crate) name: String,
    pub(crate) size: u64,
    pub(crate) kind: FileKind,
    pub(crate) year: u16,
    pub(crate) target: u16,
}

#[derive(Serialize)]
pub(crate) struct ErrorOut {
    pub(crate) kind: ErrorKind,
    pub(crate) message: String,
}

#[derive(Serialize)]
pub(crate) struct ResultOut {
    pub(crate) file_name: String,
    pub(crate) size: u64,
    pub(crate) dropped_count: usize,
}

#[derive(Serialize)]
pub(crate) struct JobOut {
    pub(crate) state: JobState,
    pub(crate) position: Option<usize>,
    pub(crate) elapsed_s: i64,
    pub(crate) estimate_s: u64,
    pub(crate) expires_at: Option<String>,
    pub(crate) error: Option<ErrorOut>,
    pub(crate) result: Option<ResultOut>,
    pub(crate) report_code: Option<String>,
    pub(crate) report_owned: bool,
    pub(crate) report_deleted: bool,
    pub(crate) already_reported: bool,
    pub(crate) incomplete: bool,
    pub(crate) confirmed_opens_in_revit: bool,
    pub(crate) name: String,
    pub(crate) size: u64,
    pub(crate) kind: FileKind,
    pub(crate) year: u16,
    pub(crate) target: u16,
}

#[derive(Deserialize)]
pub(crate) struct ConfirmRequest {
    pub(crate) opens_in_revit: bool,
}

#[derive(Deserialize)]
pub(crate) struct OpenReportRequest {
    pub(crate) size: u64,
    pub(crate) note: Option<String>,
}

pub(crate) async fn api_not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "not_found", "Not found.")
}

pub(crate) fn not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "not_found", "Job not found.")
}

pub(crate) fn expired() -> ApiError {
    ApiError::new(StatusCode::GONE, "expired", "This job has expired.")
}

pub(crate) fn load_job(s: &AppState, raw: &str) -> Result<Job, ApiError> {
    let id: JobId = raw.parse().map_err(|_| not_found())?;
    s.store.get(&id).ok_or_else(not_found)
}

/// Loads a finished job for download: 410 when expired, 409 until it is done.
pub(crate) fn done_job(s: &AppState, raw: &str) -> Result<Job, ApiError> {
    let job = load_job(s, raw)?;
    match job.state {
        JobState::Done => Ok(job),
        JobState::Expired => Err(expired()),
        _ => Err(ApiError::new(
            StatusCode::CONFLICT,
            "not_ready",
            "The result is not ready.",
        )),
    }
}

/// Adds `Cache-Control: no-store`.
pub(crate) fn no_store(result: Result<Response, ApiError>) -> Response {
    let mut resp = result.unwrap_or_else(IntoResponse::into_response);
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static(NO_STORE));
    resp
}

/// Picks the address used for rate limits: the socket peer, or with a trusted proxy the last
/// valid address in `X-Forwarded-For`. With a list of trusted proxies, the header counts only
/// when the socket peer is in that list.
pub fn client_ip(
    trust_proxy: bool,
    trusted: &[IpCidr],
    headers: &HeaderMap,
    peer: SocketAddr,
) -> IpAddr {
    let from_proxy = trusted.is_empty() || trusted.iter().any(|c| c.contains(peer.ip()));
    if trust_proxy && from_proxy {
        let forwarded = headers
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .rev()
            .find_map(|part| part.trim().parse::<IpAddr>().ok());
        if let Some(ip) = forwarded {
            return ip;
        }
    }
    peer.ip()
}

/// `<stem>_R<target>.<ext>` where stem is the original name without its last extension.
pub(crate) fn download_name(job: &Job) -> String {
    let stem = match job.name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && ext.eq_ignore_ascii_case(job.kind.ext()) => {
            return format!("{stem}_R{}.{ext}", job.target);
        }
        _ => job.name.as_str(),
    };
    format!("{stem}_R{}.{}", job.target, job.kind.ext())
}

fn ascii_fallback(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii() && !c.is_ascii_control() && c != '"' && c != '\\' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// RFC 5987 percent-encoding: only `attr-char` bytes stay as they are.
fn percent_encode_5987(name: &str) -> String {
    let mut out = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&b) {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(&mut out, "%{b:02X}");
        }
    }
    out
}

pub(crate) fn content_disposition(name: &str) -> String {
    format!(
        "attachment; filename=\"{}\"; filename*=UTF-8''{}",
        ascii_fallback(name),
        percent_encode_5987(name)
    )
}
