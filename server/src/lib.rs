//! HTTP server library for Revit version downgrade jobs, uploads, reports, and usage stats.

pub mod api;
pub mod desktop_reports;
pub mod domain;
pub mod engine;
pub mod infrastructure;
pub mod jobs;
pub mod reports;
pub mod stats;
pub mod worker;

pub use domain::{clock, eta, model};
pub use infrastructure::{cleanup, config, errors, upload, web};

use axum::Router;
use axum::extract::{MatchedPath, Request};
use axum::http::{HeaderValue, header};
use axum::middleware::{Next, from_fn};
use axum::response::Response;
use std::sync::Arc;

/// Shared state handed to every route.
#[derive(Clone)]
pub struct AppState {
    pub store: Arc<jobs::JobStore>,
    pub engine: Arc<engine::Engine>,
    pub config: Arc<config::Config>,
    pub pairs: Arc<Vec<(u16, u16)>>,
    pub clock: Arc<dyn clock::Clock>,
    pub reports: Arc<reports::Reports>,
    pub desktop_reports: Arc<desktop_reports::DesktopReportStore>,
    pub stats: Arc<stats::Stats>,
    pub errors: Arc<errors::ErrorLog>,
    /// First line of the engine's `--version`, read once at startup.
    pub engine_version: Arc<String>,
}

/// The whole HTTP application: API, uploads and (when configured) the static web files.
pub fn app(state: AppState) -> Router {
    let web_dir = state.config.web_dir.clone();
    let mut router = Router::new().merge(api::routes()).merge(upload::routes());
    if let Some(dir) = web_dir {
        router = router.fallback(move |req: Request| web::serve(dir.clone(), req));
    }
    router
        .with_state(state)
        .layer(from_fn(security_headers))
        .layer(from_fn(log_request))
}

/// Logs method, route template and status. File names, bodies and job ids never appear.
async fn log_request(req: Request, next: Next) -> Response {
    let method = req.method().clone();
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map_or_else(|| "(unmatched)".to_string(), |p| p.as_str().to_string());
    let resp = next.run(req).await;
    tracing::info!(%method, route = %route, status = resp.status().as_u16(), "request");
    resp
}

const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self' https://static.cloudflareinsights.com; connect-src 'self' https://cloudflareinsights.com; img-src 'self' data:; style-src 'self' 'unsafe-inline'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'";

/// Browser hardening for every response: same-origin content (plus the Cloudflare Web Analytics beacon), no framing,
/// HTTPS only, no content sniffing, no camera or microphone, and only the origin (never a job's address) as referrer.
async fn security_headers(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CONTENT_SECURITY_POLICY),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    h.insert(
        header::STRICT_TRANSPORT_SECURITY,
        HeaderValue::from_static("max-age=31536000"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        "permissions-policy",
        HeaderValue::from_static("camera=(), microphone=(), geolocation=(), payment=(), usb=()"),
    );
    resp
}
