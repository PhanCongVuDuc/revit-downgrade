#![cfg(test)]

mod common;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode};
use chrono::{DateTime, Duration};
use http_body_util::BodyExt;
use revit_downgrade_server::app;
use revit_downgrade_server::clock::ManualClock;
use revit_downgrade_server::desktop_reports::DesktopReportStore;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use tower::ServiceExt;

fn now() -> DateTime<chrono::Utc> {
    DateTime::from_timestamp(1_800_000_000, 0).unwrap()
}

fn peer(ip: &str) -> SocketAddr {
    format!("{ip}:50000").parse().unwrap()
}

async fn send(router: &axum::Router, req: Request<Body>) -> (StatusCode, Value) {
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, json)
}

fn post_json(uri: &str, body: Value, addr: SocketAddr) -> Request<Body> {
    let mut req = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap();
    req.extensions_mut().insert(ConnectInfo(addr));
    req
}

#[tokio::test]
async fn failed_report_streams_commits_preserves_privacy_and_deletes_by_token() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(now()));
    let state = common::test_state(dir.path(), clock);
    let router = app(state.clone());

    let input_bytes = b"RVT-ORIGINAL-BINARY-DATA";
    let log_bytes = b"{\"event\":\"error\"}\n";

    let (status, start) = send(
        &router,
        post_json(
            "/api/desktop-reports",
            json!({
                "report_type": "failed",
                "engine_version": "0.1.0",
                "kind": "rvt",
                "input_size": input_bytes.len(),
                "output_size": null,
                "year": 2026,
                "target": 2024,
                "error_kind": "failed",
                "note": "Failed during step 2025 -> 2024"
            }),
            peer("198.51.100.10"),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let upload_id = start["upload_id"].as_str().unwrap();
    let upload_token = start["upload_token"].as_str().unwrap();

    // Wrong token is rejected
    let (bad_status, _) = send(
        &router,
        Request::builder()
            .method(Method::PUT)
            .uri(format!("/api/desktop-reports/{upload_id}/input"))
            .header("x-upload-token", "wrong-token")
            .body(Body::from(input_bytes.as_slice()))
            .unwrap(),
    )
    .await;
    assert_eq!(bad_status, StatusCode::FORBIDDEN);

    // Stream input and log
    let (put_in_status, _) = send(
        &router,
        Request::builder()
            .method(Method::PUT)
            .uri(format!("/api/desktop-reports/{upload_id}/input"))
            .header("x-upload-token", upload_token)
            .body(Body::from(input_bytes.as_slice()))
            .unwrap(),
    )
    .await;
    assert_eq!(put_in_status, StatusCode::NO_CONTENT);

    let (put_log_status, _) = send(
        &router,
        Request::builder()
            .method(Method::PUT)
            .uri(format!("/api/desktop-reports/{upload_id}/log"))
            .header("x-upload-token", upload_token)
            .body(Body::from(log_bytes.as_slice()))
            .unwrap(),
    )
    .await;
    assert_eq!(put_log_status, StatusCode::NO_CONTENT);

    // Finish commit
    let (fin_status, fin) = send(
        &router,
        Request::builder()
            .method(Method::POST)
            .uri(format!("/api/desktop-reports/{upload_id}/finish"))
            .header("x-upload-token", upload_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(fin_status, StatusCode::CREATED);
    let code = fin["report_code"].as_str().unwrap();
    let delete_token = fin["delete_token"].as_str().unwrap();
    assert!(code.starts_with("R-"));
    assert_eq!(code.len(), 8);

    // Verify stored files and privacy of meta.json
    let report_dir = dir.path().join("reports").join(code);
    assert_failed_report_files(&report_dir, input_bytes, log_bytes);
    assert_delete_by_token_flow(&router, code, delete_token, &report_dir).await;
}

fn assert_failed_report_files(report_dir: &std::path::Path, input_bytes: &[u8], log_bytes: &[u8]) {
    assert_eq!(
        std::fs::read(report_dir.join("input.rvt")).unwrap(),
        input_bytes
    );
    assert_eq!(
        std::fs::read(report_dir.join("log.jsonl")).unwrap(),
        log_bytes
    );
    assert!(!report_dir.join("output.rvt").exists());
    let meta_text = std::fs::read_to_string(report_dir.join("meta.json")).unwrap();
    assert!(!meta_text.contains("198.51.100.10"));
    let meta: Value = serde_json::from_str(&meta_text).unwrap();
    assert_eq!(meta["report_type"], "failed");
    assert_eq!(meta["year"], 2026);
    assert_eq!(meta["target"], 2024);
    assert_eq!(meta["note"], "Failed during step 2025 -> 2024");
}

async fn assert_delete_by_token_flow(
    router: &axum::Router,
    code: &str,
    delete_token: &str,
    report_dir: &std::path::Path,
) {
    let (del_bad, _) = send(
        router,
        Request::builder()
            .method(Method::DELETE)
            .uri(format!("/api/desktop-reports/{code}"))
            .header("x-delete-token", "not-the-right-token")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(del_bad, StatusCode::FORBIDDEN);
    assert!(report_dir.is_dir());

    let (del_ok, _) = send(
        router,
        Request::builder()
            .method(Method::DELETE)
            .uri(format!("/api/desktop-reports/{code}"))
            .header("x-delete-token", delete_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(del_ok, StatusCode::NO_CONTENT);
    assert!(!report_dir.exists());

    let (del_missing, _) = send(
        router,
        Request::builder()
            .method(Method::DELETE)
            .uri(format!("/api/desktop-reports/{code}"))
            .header("x-delete-token", delete_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(del_missing, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn does_not_open_report_stores_input_output_and_log() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(now()));
    let state = common::test_state(dir.path(), clock);
    let router = app(state);

    let input_bytes = b"ORIGINAL-2026-FILE";
    let output_bytes = b"DOWNGRADED-2024-FILE";

    let (status, start) = send(
        &router,
        post_json(
            "/api/desktop-reports",
            json!({
                "report_type": "does_not_open",
                "engine_version": "0.1.0",
                "kind": "rfa",
                "input_size": input_bytes.len(),
                "output_size": output_bytes.len(),
                "year": 2026,
                "target": 2024,
                "note": "Revit 2024 showed corrupt dialog"
            }),
            peer("198.51.100.11"),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let upload_id = start["upload_id"].as_str().unwrap();
    let upload_token = start["upload_token"].as_str().unwrap();

    for (part, data) in [
        ("input", input_bytes.as_slice()),
        ("output", output_bytes.as_slice()),
    ] {
        let (st, _) = send(
            &router,
            Request::builder()
                .method(Method::PUT)
                .uri(format!("/api/desktop-reports/{upload_id}/{part}"))
                .header("x-upload-token", upload_token)
                .body(Body::from(data))
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::NO_CONTENT);
    }

    let (fin_status, fin) = send(
        &router,
        Request::builder()
            .method(Method::POST)
            .uri(format!("/api/desktop-reports/{upload_id}/finish"))
            .header("x-upload-token", upload_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(fin_status, StatusCode::CREATED);
    let code = fin["report_code"].as_str().unwrap();
    let report_dir = dir.path().join("reports").join(code);
    assert_eq!(
        std::fs::read(report_dir.join("input.rfa")).unwrap(),
        input_bytes
    );
    assert_eq!(
        std::fs::read(report_dir.join("output.rfa")).unwrap(),
        output_bytes
    );
    let meta: Value =
        serde_json::from_slice(&std::fs::read(report_dir.join("meta.json")).unwrap()).unwrap();
    assert_eq!(meta["report_type"], "does_not_open");
    assert_eq!(meta["kind"], "rfa");
}

#[tokio::test]
async fn rejects_oversized_files_long_notes_and_enforces_rate_limit() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(now()));
    let mut state = common::test_state(dir.path(), clock.clone());
    state.desktop_reports = Arc::new(DesktopReportStore::with_rate_limit(
        dir.path().join("desktop-reports-staging"),
        2,
    ));
    let router = app(state.clone());

    // Oversized file
    let (st, _) = send(
        &router,
        post_json(
            "/api/desktop-reports",
            json!({
                "report_type": "failed",
                "engine_version": "0.1.0",
                "kind": "rvt",
                "input_size": state.config.max_bytes + 1,
                "output_size": null
            }),
            peer("203.0.113.5"),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);

    // Note > 500 chars
    let (st, _) = send(
        &router,
        post_json(
            "/api/desktop-reports",
            json!({
                "report_type": "failed",
                "engine_version": "0.1.0",
                "kind": "rvt",
                "input_size": 10,
                "output_size": null,
                "note": "a".repeat(501)
            }),
            peer("203.0.113.5"),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // Rate limit: 2 allowed, 3rd returns 429
    for _ in 0..2 {
        let (st, _) = send(
            &router,
            post_json(
                "/api/desktop-reports",
                json!({
                    "report_type": "failed",
                    "engine_version": "0.1.0",
                    "kind": "rvt",
                    "input_size": 10,
                    "output_size": null
                }),
                peer("203.0.113.9"),
            ),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }
    let (st, _) = send(
        &router,
        post_json(
            "/api/desktop-reports",
            json!({
                "report_type": "failed",
                "engine_version": "0.1.0",
                "kind": "rvt",
                "input_size": 10,
                "output_size": null
            }),
            peer("203.0.113.9"),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);

    // Stale staging cleanup after 2 hours
    state
        .desktop_reports
        .prune_stale(now() + Duration::hours(2));
}
