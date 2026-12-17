//! Server capability metadata and public usage statistics endpoints.

use super::ApiError;
use super::dto::{NO_STORE, STATS_CACHE};
use crate::AppState;
use crate::jobs::OUTPUT_TTL_S;
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::json;

pub(crate) async fn info(State(s): State<AppState>) -> Json<serde_json::Value> {
    Json(json!({
        "max_bytes": s.config.max_bytes,
        "output_ttl_s": OUTPUT_TTL_S,
        "pairs": &*s.pairs,
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

/// Public usage totals, served from memory. While the statistics are unavailable the answer is
/// 503, never zeros.
pub(crate) async fn stats(State(s): State<AppState>) -> Response {
    match s.stats.snapshot() {
        Some(snapshot) => ([(header::CACHE_CONTROL, STATS_CACHE)], Json(snapshot)).into_response(),
        None => {
            let mut resp = ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "stats_unavailable",
                "Usage statistics are not available.",
            )
            .into_response();
            resp.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static(NO_STORE));
            resp
        }
    }
}
