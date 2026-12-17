//! JSON API under `/api`: server info, usage statistics, job creation, status, downloads,
//! deletion and reports.

mod dto;
mod error;
mod job_routes;
mod report_routes;
mod stats_routes;

pub use dto::client_ip;
pub use error::ApiError;

use crate::AppState;
use axum::Router;
use axum::routing::{any, delete, get, post};

/// Registers all `/api` HTTP routes.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/info", get(stats_routes::info))
        .route("/api/stats", get(stats_routes::stats))
        .route("/api/jobs", post(job_routes::create_job))
        .route(
            "/api/jobs/{id}",
            get(job_routes::get_job).delete(job_routes::delete_job),
        )
        .route("/api/jobs/{id}/file", get(job_routes::download_file))
        .route("/api/jobs/{id}/dropped", get(job_routes::dropped))
        .route("/api/jobs/{id}/confirm", post(job_routes::confirm_job))
        .route(
            "/api/jobs/{id}/report",
            delete(report_routes::delete_report).fallback(dto::api_not_found),
        )
        .route(
            "/api/jobs/{id}/open-report",
            post(report_routes::open_report_start),
        )
        .route(
            "/api/jobs/{id}/open-report/finish",
            post(report_routes::open_report_finish),
        )
        .merge(crate::desktop_reports::routes())
        .route("/api", any(dto::api_not_found))
        .route("/api/{*rest}", any(dto::api_not_found))
}

#[cfg(test)]
mod tests {
    use super::dto::{content_disposition, download_name};
    use super::*;
    use crate::config::IpCidr;
    use crate::jobs::{Job, NewJob};
    use crate::model::FileKind;
    use axum::http::HeaderMap;
    use std::net::{IpAddr, SocketAddr};

    fn peer() -> SocketAddr {
        "192.0.2.1:5000".parse().unwrap()
    }

    fn xff(v: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", v.parse().unwrap());
        h
    }

    #[test]
    fn forwarded_for_used_only_when_trusted() {
        let h = xff("203.0.113.9, 198.51.100.4");
        assert_eq!(client_ip(false, &[], &h, peer()), peer().ip());
        assert_eq!(
            client_ip(true, &[], &h, peer()),
            "198.51.100.4".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn forwarded_for_honored_only_from_listed_proxies() {
        let h = xff("203.0.113.9");
        let list: Vec<IpCidr> = vec!["192.0.2.0/24".parse().unwrap()];
        assert_eq!(
            client_ip(true, &list, &h, peer()),
            "203.0.113.9".parse::<IpAddr>().unwrap()
        );
        let other: SocketAddr = "198.51.100.7:5000".parse().unwrap();
        assert_eq!(client_ip(true, &list, &h, other), other.ip());
        assert_eq!(client_ip(false, &list, &h, peer()), peer().ip());
    }

    #[test]
    fn forwarded_for_skips_invalid_and_falls_back() {
        assert_eq!(
            client_ip(true, &[], &xff("203.0.113.9, garbage"), peer()),
            "203.0.113.9".parse::<IpAddr>().unwrap()
        );
        assert_eq!(client_ip(true, &[], &xff("nope"), peer()), peer().ip());
        assert_eq!(client_ip(true, &[], &HeaderMap::new(), peer()), peer().ip());
        assert_eq!(
            client_ip(true, &[], &xff("2001:db8::1"), peer()),
            "2001:db8::1".parse::<IpAddr>().unwrap()
        );
    }

    fn job_with(name: &str) -> Job {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::jobs::JobStore::new(
            dir.path().to_path_buf(),
            std::sync::Arc::new(crate::clock::SystemClock),
        );
        let ip = "10.0.0.1".parse().unwrap();
        let new = NewJob {
            name: "x.rvt".into(),
            size: 10,
            kind: FileKind::Rvt,
            year: 2026,
            target: 2025,
        };
        let mut job = store.create(new, ip, &[(2026, 2025)]).unwrap();
        job.name = name.into();
        job
    }

    #[test]
    fn download_name_keeps_only_matching_extension() {
        assert_eq!(download_name(&job_with("House.rvt")), "House_R2025.rvt");
        assert_eq!(download_name(&job_with("House.RVT")), "House_R2025.RVT");
        assert_eq!(
            download_name(&job_with("my.project.v2")),
            "my.project.v2_R2025.rvt"
        );
    }

    #[test]
    fn content_disposition_encodes_unicode_name() {
        assert_eq!(
            content_disposition("Grüße \"naïve\" (v2)_R2025.rvt"),
            "attachment; filename=\"Gr__e _na_ve_ (v2)_R2025.rvt\"; filename*=UTF-8''Gr%C3%BC%C3%9Fe%20%22na%C3%AFve%22%20%28v2%29_R2025.rvt"
        );
    }
}
