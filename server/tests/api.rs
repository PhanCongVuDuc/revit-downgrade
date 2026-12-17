#![cfg(test)]

mod common;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode};
use revit_downgrade_server::clock::ManualClock;
use revit_downgrade_server::config::Config;
use revit_downgrade_server::jobs::JobId;
use revit_downgrade_server::worker::spawn_workers;
use revit_downgrade_server::{AppState, app};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

struct Fixture {
    state: AppState,
    app: Router,
    dir: tempfile::TempDir,
}

fn setup_with(edit: impl FnOnce(&mut Config)) -> Fixture {
    setup_in(tempfile::tempdir().unwrap(), edit)
}

/// Builds the app on an existing data directory, so files can be placed there first.
fn setup_in(dir: tempfile::TempDir, edit: impl FnOnce(&mut Config)) -> Fixture {
    let clock = Arc::new(ManualClock::new(
        chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap(),
    ));
    let mut state = common::test_state(dir.path(), clock);
    let mut config = (*state.config).clone();
    edit(&mut config);
    state.config = Arc::new(config);
    let app = app(state.clone());
    Fixture { state, app, dir }
}

fn setup() -> Fixture {
    setup_with(|_| {})
}

fn start_workers(f: &Fixture) {
    spawn_workers(
        1,
        f.state.store.clone(),
        f.state.engine.clone(),
        f.state.stats.clone(),
        f.state.reports.clone(),
        f.state.errors.clone(),
        f.state.engine_version.clone(),
    );
}

fn peer(last: u8) -> SocketAddr {
    SocketAddr::from(([10, 0, 0, last], 4000))
}

fn with_peer(mut req: Request<Body>, last: u8) -> Request<Body> {
    req.extensions_mut().insert(ConnectInfo(peer(last)));
    req
}

async fn send(f: &Fixture, req: Request<Body>) -> axum::response::Response {
    f.app.clone().oneshot(with_peer(req, 1)).await.unwrap()
}

async fn body_bytes(resp: axum::response::Response) -> Vec<u8> {
    axum::body::to_bytes(resp.into_body(), 1 << 26)
        .await
        .unwrap()
        .to_vec()
}

async fn body_json(resp: axum::response::Response) -> Value {
    serde_json::from_slice(&body_bytes(resp).await).unwrap()
}

fn get(uri: &str) -> Request<Body> {
    Request::builder().uri(uri).body(Body::empty()).unwrap()
}

fn delete(uri: &str) -> Request<Body> {
    Request::builder()
        .method(Method::DELETE)
        .uri(uri)
        .body(Body::empty())
        .unwrap()
}

fn post_job(body: &Value) -> Request<Body> {
    Request::builder()
        .method(Method::POST)
        .uri("/api/jobs")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

/// Content that makes the engine stub act as a file of `year` in the given mode.
fn marker_bytes(mode: &str, year: u32) -> Vec<u8> {
    let d = tempfile::tempdir().unwrap();
    let p = common::write_marker(d.path(), "rvt", mode, Some(year));
    std::fs::read(p).unwrap()
}

fn job_body(name: &str, size: usize, year: u16, target: u16) -> Value {
    json!({"name": name, "size": size, "kind": "rvt", "year": year, "target": target})
}

/// Creates a job and returns its id.
async fn create(f: &Fixture, name: &str, data: &[u8], year: u16, target: u16) -> String {
    let resp = send(f, post_job(&job_body(name, data.len(), year, target))).await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let v = body_json(resp).await;
    let id = v["job_id"].as_str().unwrap().to_string();
    assert_eq!(v["upload_url"], format!("/api/uploads/{id}"));
    id
}

async fn upload_all(f: &Fixture, id: &str, data: &[u8]) {
    let req = Request::builder()
        .method(Method::PATCH)
        .uri(format!("/api/uploads/{id}"))
        .header("content-type", "application/offset+octet-stream")
        .header("tus-resumable", "1.0.0")
        .header("upload-offset", "0")
        .body(Body::from(data.to_vec()))
        .unwrap();
    let resp = send(f, req).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
}

async fn wait_for_state(f: &Fixture, id: &str, want: &str) -> Value {
    for _ in 0..200 {
        let v = body_json(send(f, get(&format!("/api/jobs/{id}"))).await).await;
        if v["state"] == want {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("job never reached {want}");
}

/// Full run of one job through the stub engine; returns the id once it is done.
async fn run_to_done(f: &Fixture, name: &str, data: &[u8], year: u16, target: u16) -> String {
    let id = create(f, name, data, year, target).await;
    upload_all(f, &id, data).await;
    wait_for_state(f, &id, "done").await;
    id
}

#[tokio::test]
async fn info_returns_pairs_from_engine() {
    let mut f = setup();
    let pairs = f.state.engine.capabilities().await.unwrap();
    assert!(pairs.contains(&(2026, 2025)));
    f.state.pairs = Arc::new(pairs.clone());
    f.app = app(f.state.clone());
    let resp = send(&f, get("/api/info")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_json(resp).await;
    assert_eq!(v["max_bytes"], 1_073_741_824u64);
    assert_eq!(v["output_ttl_s"], 7200);
    assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
    let got: Vec<(u16, u16)> = serde_json::from_value(v["pairs"].clone()).unwrap();
    assert_eq!(got, pairs);
}

#[tokio::test]
async fn create_upload_run_download_flow() {
    let f = setup();
    start_workers(&f);
    let data = marker_bytes("ok", 2026);
    let id = create(&f, "House.rvt", &data, 2026, 2025).await;

    let v = body_json(send(&f, get(&format!("/api/jobs/{id}"))).await).await;
    assert_eq!(v["state"], "waiting_upload");
    assert_eq!(v["position"], Value::Null);
    assert_eq!(v["result"], Value::Null);

    upload_all(&f, &id, &data).await;
    let v = wait_for_state(&f, &id, "done").await;
    assert_eq!(v["error"], Value::Null);
    assert_eq!(v["report_code"], Value::Null);
    assert_eq!(v["result"]["file_name"], "House_R2025.rvt");
    assert_eq!(v["result"]["dropped_count"], 72);
    assert!(v["expires_at"].as_str().unwrap().ends_with('Z'));

    let resp = send(&f, get(&format!("/api/jobs/{id}/file"))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["content-type"], "application/octet-stream");
    let len: usize = resp.headers()["content-length"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(resp.headers()["cache-control"], "no-store");
    assert_eq!(resp.headers()["x-content-type-options"], "nosniff");
    let bytes = body_bytes(resp).await;
    assert_eq!(bytes.len(), len);
    assert_eq!(bytes, data);
    assert_eq!(v["result"]["size"], len);

    let resp = send(&f, get(&format!("/api/jobs/{id}/dropped"))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["cache-control"], "no-store");
    let list = body_json(resp).await;
    let list = list.as_array().unwrap();
    assert_eq!(list.len(), 72);
    for e in list {
        let mut keys: Vec<&str> = e.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(keys, ["cascade_from", "class", "element_id", "reason"]);
    }
}

#[tokio::test]
async fn download_keeps_unicode_name() {
    let f = setup();
    start_workers(&f);
    let data = marker_bytes("ok", 2026);
    let id = run_to_done(&f, "Grüße \"naïve\" (v2).rvt", &data, 2026, 2025).await;
    let resp = send(&f, get(&format!("/api/jobs/{id}/file"))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()["content-disposition"],
        "attachment; filename=\"Gr__e _na_ve_ (v2)_R2025.rvt\"; filename*=UTF-8''Gr%C3%BC%C3%9Fe%20%22na%C3%AFve%22%20%28v2%29_R2025.rvt"
    );
}

#[tokio::test]
async fn delete_removes_files() {
    let f = setup();
    start_workers(&f);
    let data = marker_bytes("ok", 2026);
    let id = run_to_done(&f, "House.rvt", &data, 2026, 2025).await;
    let dir = f.dir.path().join("jobs").join(&id);
    assert!(dir.exists());
    let resp = send(&f, delete(&format!("/api/jobs/{id}"))).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert!(!dir.exists());
    let resp = send(&f, get(&format!("/api/jobs/{id}"))).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let resp = send(&f, delete(&format!("/api/jobs/{id}"))).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn delete_waiting_job_removes_directory() {
    let f = setup();
    let data = marker_bytes("ok", 2026);
    let id = create(&f, "House.rvt", &data, 2026, 2025).await;
    let resp = send(&f, delete(&format!("/api/jobs/{id}"))).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert!(!f.dir.path().join("jobs").join(&id).exists());
}

#[tokio::test]
async fn delete_running_job_cancels_engine() {
    let f = setup();
    start_workers(&f);
    let data = marker_bytes("hang", 2026);
    let id = create(&f, "House.rvt", &data, 2026, 2025).await;
    upload_all(&f, &id, &data).await;
    let job = f.state.store.get(&id.parse::<JobId>().unwrap()).unwrap();
    let pid_file = f.state.store.paths().output_path(&job).with_extension("rvt.pid");
    let pid = common::wait_for_pid(&pid_file).await;
    assert!(common::process_alive(pid));

    let resp = send(&f, delete(&format!("/api/jobs/{id}"))).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let dir = f.dir.path().join("jobs").join(&id);
    wait_until_stopped(&dir, pid).await;
    assert!(!common::process_alive(pid));
    assert!(!dir.exists());
    let resp = send(&f, get(&format!("/api/jobs/{id}"))).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

async fn wait_until_stopped(dir: &std::path::Path, pid: u32) {
    for _ in 0..100 {
        if !dir.exists() && !common::process_alive(pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn assert_bad_id_not_found(f: &Fixture, id: &str) {
    for uri in [
        format!("/api/jobs/{id}"),
        format!("/api/jobs/{id}/file"),
        format!("/api/jobs/{id}/dropped"),
    ] {
        let resp = send(f, get(&uri)).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{uri}");
        assert_eq!(body_json(resp).await["error"]["code"], "not_found");
    }
    let resp = send(f, delete(&format!("/api/jobs/{id}"))).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn bad_id_is_404() {
    let f = setup();
    for id in [
        "nothex",
        "ABCDEF0123456789ABCDEF0123456789",
        "0123456789abcdef",
        "..%2f..%2fetc",
    ] {
        assert_bad_id_not_found(&f, id).await;
    }
    let unknown = JobId::random();
    let resp = send(&f, get(&format!("/api/jobs/{unknown}"))).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn file_before_done_is_409() {
    let f = setup();
    let data = marker_bytes("ok", 2026);
    let id = create(&f, "House.rvt", &data, 2026, 2025).await;
    for suffix in ["file", "dropped"] {
        let resp = send(&f, get(&format!("/api/jobs/{id}/{suffix}"))).await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        assert_eq!(body_json(resp).await["error"]["code"], "not_ready");
    }
}

#[tokio::test]
async fn create_validates_name_and_size() {
    let f = setup();
    let cases = [
        (
            job_body("", 10, 2026, 2025),
            StatusCode::UNPROCESSABLE_ENTITY,
            "bad_name",
        ),
        (
            job_body(&format!("{}.rvt", "a".repeat(252)), 10, 2026, 2025),
            StatusCode::UNPROCESSABLE_ENTITY,
            "bad_name",
        ),
        (
            job_body("House.rvt", 0, 2026, 2025),
            StatusCode::UNPROCESSABLE_ENTITY,
            "bad_size",
        ),
        (
            job_body("House.rvt", 2_000_000_000, 2026, 2025),
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
        ),
        (
            job_body("House.rvt", 10, 2026, 2030),
            StatusCode::UNPROCESSABLE_ENTITY,
            "unsupported_pair",
        ),
    ];
    for (body, status, code) in cases {
        let resp = send(&f, post_job(&body)).await;
        assert_eq!(resp.status(), status, "{code}");
        assert_eq!(body_json(resp).await["error"]["code"], code);
    }
    // Exactly 255 characters is fine.
    let name = format!("{}.rvt", "é".repeat(251));
    let resp = send(&f, post_job(&job_body(&name, 10, 2026, 2025))).await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    // Malformed JSON.
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/jobs")
        .header("content-type", "application/json")
        .body(Body::from("{nope"))
        .unwrap();
    let resp = send(&f, req).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(resp).await["error"]["code"], "bad_request");
}

#[tokio::test]
async fn job_json_has_no_internal_fields() {
    let f = setup();
    start_workers(&f);
    let data = marker_bytes("ok", 2026);
    let id = run_to_done(&f, "House.rvt", &data, 2026, 2025).await;
    let resp = send(&f, get(&format!("/api/jobs/{id}"))).await;
    assert_eq!(resp.headers()["cache-control"], "no-store");
    let v = body_json(resp).await;
    let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "already_reported",
            "confirmed_opens_in_revit",
            "elapsed_s",
            "error",
            "estimate_s",
            "expires_at",
            "incomplete",
            "kind",
            "name",
            "position",
            "report_code",
            "report_deleted",
            "report_owned",
            "result",
            "size",
            "state",
            "target",
            "year"
        ]
    );
    assert_eq!(v["name"], "House.rvt");
    assert_eq!(v["kind"], "rvt");
    assert_eq!(v["year"], 2026);
    assert_eq!(v["target"], 2025);
    assert_eq!(v["size"], data.len());
    let mut rkeys: Vec<&str> = v["result"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    rkeys.sort();
    assert_eq!(rkeys, ["dropped_count", "file_name", "size"]);
    let text = v.to_string();
    assert!(!text.contains("10.0.0.1"));
    assert!(!text.contains("jobs"));
    assert!(!text.contains(&id));
}

#[tokio::test]
async fn failed_job_reports_error() {
    let f = setup();
    start_workers(&f);
    let data = marker_bytes("refuse", 2026);
    let id = create(&f, "House.rvt", &data, 2026, 2025).await;
    upload_all(&f, &id, &data).await;
    let v = wait_for_state(&f, &id, "failed").await;
    assert_eq!(v["error"]["kind"], "refused");
    assert!(v["error"]["message"].is_string());
    assert_eq!(v["result"], Value::Null);
}

#[tokio::test]
async fn queued_job_shows_position_and_estimate() {
    let f = setup();
    let size = 3 * 1024 * 1024;
    let resp = send(&f, post_job(&job_body("House.rvt", size, 2026, 2024))).await;
    let id = body_json(resp).await["job_id"]
        .as_str()
        .unwrap()
        .to_string();
    // Pretend the upload finished; no worker runs, so the job stays queued.
    f.state.store.uploads().mark_uploaded(&id.parse().unwrap());
    let v = body_json(send(&f, get(&format!("/api/jobs/{id}"))).await).await;
    assert_eq!(v["state"], "queued");
    assert_eq!(v["position"], 0);
    // (1 s + 0.19 s x 3 MiB x 2 steps) x 1.15, rounded up.
    assert_eq!(v["estimate_s"], 3);
    assert_eq!(v["elapsed_s"], 0);
}

fn forwarded_job_req(forwarded: &str) -> Request<Body> {
    let mut req = post_job(&job_body("House.rvt", 10, 2026, 2025));
    req.headers_mut()
        .insert("x-forwarded-for", forwarded.parse().unwrap());
    req
}

async fn assert_forwarded_trust_behavior(f: &Fixture, expect_honored: bool, label: &str) {
    for _ in 0..2 {
        let r = send(f, forwarded_job_req("203.0.113.1")).await;
        assert_eq!(r.status(), StatusCode::CREATED);
    }
    let r3 = send(f, forwarded_job_req("203.0.113.2")).await;
    let want = if expect_honored {
        StatusCode::CREATED
    } else {
        StatusCode::TOO_MANY_REQUESTS
    };
    assert_eq!(r3.status(), want, "{label}");
}

#[tokio::test]
async fn forwarded_for_used_only_when_trusted() {
    for trusted in [false, true] {
        let f = setup_with(|c| c.trust_proxy = trusted);
        assert_forwarded_trust_behavior(&f, trusted, "trust_proxy").await;
    }
}

#[tokio::test]
async fn build_without_prerendered_pages_serves_index_for_every_address() {
    let web = tempfile::tempdir().unwrap();
    std::fs::write(web.path().join("index.html"), "<html>home</html>").unwrap();
    std::fs::write(web.path().join("app.js"), "console.log(1)").unwrap();
    let path = web.path().to_path_buf();
    let f = setup_with(move |c| c.web_dir = Some(path));
    for uri in ["/", "/convert/steps"] {
        let resp = send(&f, get(uri)).await;
        assert_eq!(resp.status(), StatusCode::OK, "{uri}");
        assert_eq!(body_bytes(resp).await, b"<html>home</html>");
    }
    let resp = send(&f, get("/app.js")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_bytes(resp).await, b"console.log(1)");
}

/// A web directory laid out like the build: the shell, prerendered pages, the 404 page and a hashed asset.
fn prerendered_web() -> tempfile::TempDir {
    let web = tempfile::tempdir().unwrap();
    let pages = web.path().join("pages");
    std::fs::create_dir_all(pages.join("guides")).unwrap();
    std::fs::create_dir_all(web.path().join("assets")).unwrap();
    std::fs::write(web.path().join("index.html"), "<html>shell</html>").unwrap();
    std::fs::write(web.path().join("robots.txt"), "User-agent: *").unwrap();
    std::fs::write(web.path().join("og-image.png"), "png").unwrap();
    std::fs::write(
        web.path().join("assets").join("index-abc.js"),
        "console.log(1)",
    )
    .unwrap();
    std::fs::write(pages.join("index.html"), "<html>home</html>").unwrap();
    std::fs::write(pages.join("revit-2026-to-2024.html"), "<html>pair</html>").unwrap();
    std::fs::write(pages.join("guides.html"), "<html>guides</html>").unwrap();
    std::fs::write(
        pages.join("guides").join("compat.html"),
        "<html>guide</html>",
    )
    .unwrap();
    std::fs::write(pages.join("404.html"), "<html>not found</html>").unwrap();
    std::fs::create_dir_all(pages.join("vi")).unwrap();
    std::fs::write(pages.join("vi.html"), "<html>trang chu</html>").unwrap();
    std::fs::write(
        pages.join("vi").join("guides.html"),
        "<html>huong dan</html>",
    )
    .unwrap();
    std::fs::write(
        pages.join("vi").join("404.html"),
        "<html>khong tim thay</html>",
    )
    .unwrap();
    web
}

#[tokio::test]
async fn prerendered_pages_are_served_at_their_address() {
    let web = prerendered_web();
    let path = web.path().to_path_buf();
    let f = setup_with(move |c| c.web_dir = Some(path));
    for (uri, body) in [
        ("/", "<html>home</html>"),
        ("/revit-2026-to-2024", "<html>pair</html>"),
        ("/guides", "<html>guides</html>"),
        ("/guides/compat", "<html>guide</html>"),
        ("/vi", "<html>trang chu</html>"),
        ("/vi/guides", "<html>huong dan</html>"),
    ] {
        let resp = send(&f, get(uri)).await;
        assert_eq!(resp.status(), StatusCode::OK, "{uri}");
        assert_eq!(resp.headers()["content-type"], "text/html; charset=utf-8");
        assert_eq!(resp.headers()["cache-control"], "no-cache");
        assert_eq!(body_bytes(resp).await, body.as_bytes(), "{uri}");
    }
}

#[tokio::test]
async fn unknown_addresses_get_the_404_page() {
    let web = prerendered_web();
    let path = web.path().to_path_buf();
    let f = setup_with(move |c| c.web_dir = Some(path));
    for uri in [
        "/no-such-page",
        "/revit-2022-to-2021",
        "/guides/nope",
        "/llms-missing.txt",
        "/assets/gone.js",
        "/pages/guides.html",
        "/404",
        "/Guides",
    ] {
        let resp = send(&f, get(uri)).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{uri}");
        assert_eq!(body_bytes(resp).await, b"<html>not found</html>", "{uri}");
    }
}

#[tokio::test]
async fn unknown_vietnamese_addresses_get_the_vietnamese_404_page() {
    let web = prerendered_web();
    let path = web.path().to_path_buf();
    let f = setup_with(move |c| c.web_dir = Some(path));
    for uri in ["/vi/no-such-page", "/vi/guides/nope", "/vi/404"] {
        let resp = send(&f, get(uri)).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{uri}");
        assert_eq!(
            body_bytes(resp).await,
            b"<html>khong tim thay</html>",
            "{uri}"
        );
    }
}

#[tokio::test]
async fn one_address_per_page() {
    let web = prerendered_web();
    let path = web.path().to_path_buf();
    let f = setup_with(move |c| c.web_dir = Some(path));
    for (uri, target) in [
        ("/index.html", "/"),
        ("/guides/", "/guides"),
        ("/revit-2026-to-2024/", "/revit-2026-to-2024"),
        ("/guides/?x=1", "/guides?x=1"),
    ] {
        let resp = send(&f, get(uri)).await;
        assert_eq!(resp.status(), StatusCode::PERMANENT_REDIRECT, "{uri}");
        assert_eq!(resp.headers()["location"], target, "{uri}");
    }
}

#[tokio::test]
async fn a_job_address_gets_the_shell_kept_out_of_search() {
    let web = prerendered_web();
    let path = web.path().to_path_buf();
    let f = setup_with(move |c| c.web_dir = Some(path));
    let resp = send(&f, get("/job/0123456789abcdef0123456789abcdef")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["x-robots-tag"], "noindex");
    assert_eq!(body_bytes(resp).await, b"<html>shell</html>");
}

#[tokio::test]
async fn hashed_assets_are_cached_for_a_year_images_for_a_week_other_files_for_an_hour() {
    let web = prerendered_web();
    let path = web.path().to_path_buf();
    let f = setup_with(move |c| c.web_dir = Some(path));
    let resp = send(&f, get("/assets/index-abc.js")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()["cache-control"],
        "public, max-age=31536000, immutable"
    );
    assert_eq!(body_bytes(resp).await, b"console.log(1)");
    let resp = send(&f, get("/og-image.png")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["cache-control"], "public, max-age=604800");
    let resp = send(&f, get("/robots.txt")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["cache-control"], "public, max-age=3600");
}

async fn assert_unknown_api_routes_404(f: &Fixture) {
    for uri in ["/api/nope", "/api/jobs/x/y/z", "/api"] {
        let resp = send(f, get(uri)).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{uri}");
        assert_eq!(body_json(resp).await["error"]["code"], "not_found");
    }
}

#[tokio::test]
async fn api_unknown_route_is_json_404() {
    let web = tempfile::tempdir().unwrap();
    std::fs::write(web.path().join("index.html"), "<html></html>").unwrap();
    let path = web.path().to_path_buf();
    for f in [setup(), setup_with(move |c| c.web_dir = Some(path))] {
        assert_unknown_api_routes_404(&f).await;
    }
}

#[tokio::test]
async fn disk_full_upload_fails_job_and_closes_upload() {
    let f = setup();
    let data = marker_bytes("ok", 2026);
    let id = create(&f, "House.rvt", &data, 2026, 2025).await;
    // A directory at the input path makes storing the upload fail.
    let job = f.state.store.get(&id.parse().unwrap()).unwrap();
    std::fs::create_dir_all(f.state.store.paths().input_path(&job)).unwrap();
    let req = Request::builder()
        .method(Method::PATCH)
        .uri(format!("/api/uploads/{id}"))
        .header("content-type", "application/offset+octet-stream")
        .header("tus-resumable", "1.0.0")
        .header("upload-offset", "0")
        .body(Body::from(data.clone()))
        .unwrap();
    let resp = send(&f, req).await;
    assert_eq!(resp.status(), StatusCode::INSUFFICIENT_STORAGE);
    assert_eq!(body_json(resp).await["error"]["code"], "storage_error");
    let head = Request::builder()
        .method(Method::HEAD)
        .uri(format!("/api/uploads/{id}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&f, head).await.status(), StatusCode::CONFLICT);
    let v = body_json(send(&f, get(&format!("/api/jobs/{id}"))).await).await;
    assert_eq!(v["state"], "failed");
    assert_eq!(v["error"]["kind"], "disk_full");
}

#[tokio::test]
async fn full_disk_budget_is_503_server_full() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(
        chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap(),
    ));
    let mut state = common::test_state(dir.path(), clock.clone());
    state.store = Arc::new(
        revit_downgrade_server::jobs::JobStore::new(dir.path().to_path_buf(), clock)
            .with_disk_budget(100),
    );
    let f = Fixture {
        app: app(state.clone()),
        state,
        dir,
    };
    let r = send(&f, post_job(&job_body("A.rvt", 50, 2026, 2025))).await;
    assert_eq!(r.status(), StatusCode::CREATED);
    let r = with_peer(post_job(&job_body("B.rvt", 1, 2026, 2025)), 2);
    let r = f.app.clone().oneshot(r).await.unwrap();
    assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(r.headers()["retry-after"], "600");
    assert_eq!(body_json(r).await["error"]["code"], "server_full");
}

fn setup_trusted_proxy_list(list: &str) -> Fixture {
    setup_with(|c| {
        c.trust_proxy = true;
        c.trusted_proxies = vec![list.parse().unwrap()];
    })
}

#[tokio::test]
async fn forwarded_for_honored_only_from_trusted_proxy_list() {
    for (list, honored) in [("10.0.0.1", true), ("10.9.0.0/16", false)] {
        let f = setup_trusted_proxy_list(list);
        assert_forwarded_trust_behavior(&f, honored, list).await;
    }
}

#[tokio::test]
async fn responses_carry_security_headers() {
    let web = tempfile::tempdir().unwrap();
    std::fs::write(web.path().join("index.html"), "<html>home</html>").unwrap();
    let path = web.path().to_path_buf();
    let f = setup_with(move |c| c.web_dir = Some(path));
    for uri in ["/", "/job/abc", "/api/info"] {
        let resp = send(&f, get(uri)).await;
        let h = resp.headers();
        assert_eq!(
            h["content-security-policy"],
            "default-src 'self'; script-src 'self' https://static.cloudflareinsights.com; connect-src 'self' https://cloudflareinsights.com; img-src 'self' data:; style-src 'self' 'unsafe-inline'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'",
            "{uri}"
        );
        assert_eq!(h["x-frame-options"], "DENY");
        assert_eq!(h["referrer-policy"], "strict-origin-when-cross-origin");
        assert_eq!(h["strict-transport-security"], "max-age=31536000");
        assert_eq!(h["x-content-type-options"], "nosniff");
        assert_eq!(
            h["permissions-policy"],
            "camera=(), microphone=(), geolocation=(), payment=(), usb=()"
        );
    }
}

/// Sends a request as the given client behind the (trusted) proxy.
async fn send_from(f: &Fixture, client: &str, mut req: Request<Body>) -> axum::response::Response {
    req.headers_mut()
        .insert("x-forwarded-for", client.parse().unwrap());
    send(f, req).await
}

/// Runs one job to its final state, as the given client.
async fn run_from(f: &Fixture, client: &str, mode: &str, want: &str) -> String {
    let data = marker_bytes(mode, 2026);
    let resp = send_from(
        f,
        client,
        post_job(&job_body("House.rvt", data.len(), 2026, 2025)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let id = body_json(resp).await["job_id"]
        .as_str()
        .unwrap()
        .to_string();
    upload_all(f, &id, &data).await;
    wait_for_state(f, &id, want).await;
    id
}

async fn stats(f: &Fixture) -> Value {
    let resp = send(f, get("/api/stats")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    body_json(resp).await
}

/// Waits (up to 5 s) until `/api/stats` shows `field == want`: the count is written just after the
/// job reaches its final state.
async fn wait_for_stat(f: &Fixture, field: &str, want: u64) -> Value {
    for _ in 0..100 {
        let v = stats(f).await;
        if v[field] == want {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{field} never reached {want}: {}", stats(f).await);
}

#[tokio::test]
async fn stats_new_server_is_zero_and_cacheable() {
    let f = setup();
    let resp = send(&f, get("/api/stats")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["cache-control"], "public, max-age=60");
    let since = f.state.clock.now().format("%Y-%m-%d").to_string();
    assert_eq!(
        body_json(resp).await,
        json!({"since": since, "people": 0, "succeeded": 0, "failed": 0, "pending": 0, "fixed": 0})
    );
}

#[tokio::test]
async fn stats_count_outcomes_and_kept_files() {
    let f = setup();
    start_workers(&f);
    run_from(&f, "203.0.113.1", "ok", "done").await;
    run_from(&f, "203.0.113.1", "ok", "done").await;
    run_from(&f, "203.0.113.1", "fail", "failed").await;
    wait_for_stat(&f, "succeeded", 2).await;
    let v = wait_for_stat(&f, "failed", 1).await;
    assert_eq!((&v["pending"], &v["fixed"]), (&json!(1), &json!(0)));
    assert_eq!(v["people"], 1);
    assert!(v.get("contributed").is_none());
}

#[tokio::test]
async fn a_failed_job_shows_the_report_it_made() {
    let f = setup();
    start_workers(&f);
    let id = run_from(&f, "203.0.113.1", "fail", "failed").await;
    let v = body_json(send(&f, get(&format!("/api/jobs/{id}"))).await).await;
    let code = v["report_code"].as_str().unwrap();
    assert!(code.starts_with("R-") && code.len() == 8, "{code}");
    assert_eq!(v["report_owned"], true);
    assert_eq!(v["report_deleted"], false);
    assert_eq!(v["already_reported"], false);
    assert!(f.dir.path().join("reports").join(code).is_dir());
}

#[tokio::test]
async fn a_failing_file_sent_again_counts_once_and_shows_the_same_report() {
    let f = setup_with(|c| c.trust_proxy = true);
    start_workers(&f);
    let first = run_from(&f, "203.0.113.1", "fail", "failed").await;
    let v = body_json(send(&f, get(&format!("/api/jobs/{first}"))).await).await;
    let code = v["report_code"].clone();
    assert!(code.is_string());

    let again = run_from(&f, "203.0.113.2", "fail", "failed").await;
    // It is there as soon as the job shows as failed.
    let v = body_json(send(&f, get(&format!("/api/jobs/{again}"))).await).await;
    assert_eq!(v["already_reported"], true);
    assert_eq!(v["report_owned"], false);
    assert_eq!(v["report_code"], code);
    let v = stats(&f).await;
    assert_eq!(
        (&v["failed"], &v["pending"], &v["people"]),
        (&json!(1), &json!(1), &json!(2))
    );
    let reports = std::fs::read_dir(f.dir.path().join("reports"))
        .unwrap()
        .count();
    assert_eq!(reports, 1);
}

#[tokio::test]
async fn a_report_that_is_gone_is_made_again() {
    let f = setup_with(|c| c.trust_proxy = true);
    start_workers(&f);
    let first = run_from(&f, "203.0.113.1", "fail", "failed").await;
    let v = body_json(send(&f, get(&format!("/api/jobs/{first}"))).await).await;
    let code = v["report_code"].as_str().unwrap().to_string();
    std::fs::remove_dir_all(f.dir.path().join("reports").join(&code)).unwrap();

    let again = run_from(&f, "203.0.113.2", "fail", "failed").await;
    let v = body_json(send(&f, get(&format!("/api/jobs/{again}"))).await).await;
    assert_eq!(v["report_owned"], true);
    assert_ne!(v["report_code"], json!(code));
    let v = stats(&f).await;
    assert_eq!((&v["failed"], &v["pending"]), (&json!(1), &json!(1)));
}

#[tokio::test]
async fn posting_a_report_is_gone() {
    let f = setup();
    start_workers(&f);
    let id = run_from(&f, "203.0.113.1", "fail", "failed").await;
    let resp = send(
        &f,
        Request::builder()
            .method(Method::POST)
            .uri(format!("/api/jobs/{id}/report"))
            .header("content-type", "application/json")
            .body(Body::from(r#"{"consent":true}"#))
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_refused_file_is_not_a_failure() {
    let f = setup();
    start_workers(&f);
    run_from(&f, "203.0.113.1", "refuse", "failed").await;
    let v = wait_for_stat(&f, "people", 1).await;
    assert_eq!(v["failed"], 0);
}

#[tokio::test]
async fn stats_skip_cancelled_job() {
    let f = setup();
    start_workers(&f);
    let data = marker_bytes("hang", 2026);
    let id = create(&f, "House.rvt", &data, 2026, 2025).await;
    upload_all(&f, &id, &data).await;
    wait_for_state(&f, &id, "running").await;
    let resp = send(&f, delete(&format!("/api/jobs/{id}"))).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let dir = f.dir.path().join("jobs").join(&id);
    wait_until_dir_gone(&dir).await;
    assert!(!dir.exists());
    let v = stats(&f).await;
    assert_eq!((&v["succeeded"], &v["failed"]), (&json!(0), &json!(0)));
    assert_eq!(v["people"], 0);
}

async fn wait_until_dir_gone(dir: &std::path::Path) {
    for _ in 0..100 {
        if !dir.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn stats_people_by_forwarded_address() {
    let f = setup_with(|c| c.trust_proxy = true);
    start_workers(&f);
    // IPv4 A converts 2 files, IPv4 B 1 file (it fails), and two addresses of one IPv6 /64 network
    // convert one file each.
    run_from(&f, "203.0.113.1", "ok", "done").await;
    run_from(&f, "203.0.113.1", "ok", "done").await;
    run_from(&f, "203.0.113.2", "fail", "failed").await;
    run_from(&f, "2001:db8:1:2::1", "ok", "done").await;
    run_from(&f, "2001:db8:1:2::2", "ok", "done").await;
    wait_for_stat(&f, "failed", 1).await;
    let v = wait_for_stat(&f, "succeeded", 4).await;
    assert_eq!(
        (&v["people"], &v["failed"], &v["pending"]),
        (&json!(3), &json!(1), &json!(1))
    );
    let text = std::fs::read_to_string(f.dir.path().join("stats").join("stats.json")).unwrap();
    assert!(!text.contains("203.0.113"));
    assert!(!text.contains("2001:db8"));
}

#[tokio::test]
async fn stats_corrupt_file_is_503_and_downgrades_still_work() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("stats")).unwrap();
    let file = dir.path().join("stats").join("stats.json");
    std::fs::write(&file, "{").unwrap();
    let f = setup_in(dir, |_| {});
    start_workers(&f);

    let resp = send(&f, get("/api/stats")).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(resp.headers()["cache-control"], "no-store");
    let v = body_json(resp).await;
    assert_eq!(v["error"]["code"], "stats_unavailable");
    assert_eq!(v["error"]["message"], "Usage statistics are not available.");

    let data = marker_bytes("ok", 2026);
    run_to_done(&f, "House.rvt", &data, 2026, 2025).await;
    let resp = send(&f, get("/api/stats")).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(std::fs::read(&file).unwrap(), b"{");
}

#[tokio::test]
async fn stats_survive_restarts() {
    let f = setup_with(|c| c.trust_proxy = true);
    start_workers(&f);
    run_from(&f, "203.0.113.1", "ok", "done").await;
    run_from(&f, "203.0.113.2", "fail", "failed").await;
    wait_for_stat(&f, "failed", 1).await;
    let before = wait_for_stat(&f, "succeeded", 1).await;
    assert_eq!(before["pending"], 1);
    assert_eq!(before["people"], 2);

    // Restart three times on the same data directory, the way the server starts.
    let mut f = f;
    for _ in 0..3 {
        let Fixture { dir, .. } = f;
        revit_downgrade_server::cleanup::wipe_jobs_dir(dir.path()).unwrap();
        f = setup_in(dir, |c| c.trust_proxy = true);
        assert_eq!(stats(&f).await, before);
    }

    // A client counted before the restarts: only the succeeded total moves, so the key held too.
    start_workers(&f);
    run_from(&f, "203.0.113.1", "ok", "done").await;
    let after = wait_for_stat(&f, "succeeded", 2).await;
    assert_eq!(after["failed"], before["failed"]);
    assert_eq!(after["pending"], before["pending"]);
    assert_eq!(after["people"], before["people"]);
    assert_eq!(after["since"], before["since"]);
}

// "Does not open in Revit" reports.

fn post_open_report(id: &str, body: &str) -> Request<Body> {
    Request::builder()
        .method(Method::POST)
        .uri(format!("/api/jobs/{id}/open-report"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn open_body(size: usize, note: Option<&str>) -> String {
    match note {
        Some(n) => json!({ "consent": true, "size": size, "note": n }),
        None => json!({ "consent": true, "size": size }),
    }
    .to_string()
}

fn patch_open_report(id: &str, offset: usize, bytes: &[u8]) -> Request<Body> {
    Request::builder()
        .method(Method::PATCH)
        .uri(format!("/api/jobs/{id}/open-report/upload"))
        .header("content-type", "application/offset+octet-stream")
        .header("tus-resumable", "1.0.0")
        .header("upload-offset", offset.to_string())
        .body(Body::from(bytes.to_vec()))
        .unwrap()
}

fn head_open_report(id: &str) -> Request<Body> {
    Request::builder()
        .method(Method::HEAD)
        .uri(format!("/api/jobs/{id}/open-report/upload"))
        .header("tus-resumable", "1.0.0")
        .body(Body::empty())
        .unwrap()
}

fn finish_open_report(id: &str) -> Request<Body> {
    Request::builder()
        .method(Method::POST)
        .uri(format!("/api/jobs/{id}/open-report/finish"))
        .body(Body::empty())
        .unwrap()
}

/// A done job of `client` and the bytes of its original.
async fn done_from(f: &Fixture, client: &str) -> (String, Vec<u8>) {
    let id = run_from(f, client, "ok", "done").await;
    (id, marker_bytes("ok", 2026))
}

/// Opens the report, sends the whole original and finishes; returns the report code.
async fn report_unopenable(f: &Fixture, client: &str, id: &str, data: &[u8]) -> String {
    let resp = send_from(
        f,
        client,
        post_open_report(id, &open_body(data.len(), None)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let resp = send_from(f, client, patch_open_report(id, 0, data)).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let resp = send_from(f, client, finish_open_report(id)).await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    body_json(resp).await["report_code"]
        .as_str()
        .unwrap()
        .to_string()
}

fn job_of(f: &Fixture, id: &str) -> revit_downgrade_server::jobs::Job {
    f.state.store.get(&id.parse().unwrap()).unwrap()
}

fn report_codes(f: &Fixture) -> Vec<String> {
    match std::fs::read_dir(f.dir.path().join("reports")) {
        Ok(entries) => entries
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect(),
        Err(_) => Vec::new(),
    }
}

async fn error_code(resp: axum::response::Response) -> (StatusCode, Value) {
    let status = resp.status();
    (status, body_json(resp).await["error"]["code"].clone())
}

#[tokio::test]
async fn open_report_full_flow_makes_a_report_and_moves_the_counts() {
    let f = setup_with(|c| c.trust_proxy = true);
    start_workers(&f);
    let client = "203.0.113.10";
    let (id, data) = done_from(&f, client).await;
    let before = wait_for_stat(&f, "succeeded", 1).await;
    assert_eq!(
        (&before["failed"], &before["pending"]),
        (&json!(0), &json!(0))
    );

    let note = "Revit says the file is corrupt";
    let resp = send_from(
        &f,
        client,
        post_open_report(&id, &open_body(data.len(), Some(note))),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    assert_eq!(resp.headers()["cache-control"], "no-store");
    assert_eq!(
        body_json(resp).await["upload_url"],
        format!("/api/jobs/{id}/open-report/upload")
    );

    let half = data.len() / 2;
    let resp = send_from(&f, client, patch_open_report(&id, 0, &data[..half])).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert_eq!(resp.headers()["upload-offset"], half.to_string().as_str());
    let resp = send_from(&f, client, head_open_report(&id)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["upload-offset"], half.to_string().as_str());
    assert_eq!(
        resp.headers()["upload-length"],
        data.len().to_string().as_str()
    );
    assert_eq!(resp.headers()["tus-resumable"], "1.0.0");
    let resp = send_from(&f, client, patch_open_report(&id, half, &data[half..])).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let resp = send_from(&f, client, finish_open_report(&id)).await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    assert_eq!(resp.headers()["cache-control"], "no-store");
    let code = body_json(resp).await["report_code"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(code.starts_with("R-") && code.len() == 8, "{code}");

    let dir = f.dir.path().join("reports").join(&code);
    assert_eq!(std::fs::read(dir.join("input.rvt")).unwrap(), data);
    assert_eq!(std::fs::read(dir.join("output.rvt")).unwrap(), data);
    let meta: Value =
        serde_json::from_slice(&std::fs::read(dir.join("meta.json")).unwrap()).unwrap();
    assert_eq!(meta["report_type"], "does_not_open");
    assert_eq!(meta["kind"], "rvt");
    assert_eq!(meta["size"], data.len());
    assert_eq!(meta["year"], 2026);
    assert_eq!(meta["target"], 2025);
    assert_eq!(meta["note"], note);
    assert!(meta["done_at"].is_string() && meta["reported_at"].is_string());
    let text = std::fs::read_to_string(dir.join("meta.json")).unwrap();
    assert!(!text.contains("House") && !text.contains(client));

    let v = body_json(send(&f, get(&format!("/api/jobs/{id}"))).await).await;
    assert_eq!(v["state"], "done");
    assert_eq!(v["report_code"], code.as_str());
    let resp = send(&f, get(&format!("/api/jobs/{id}/file"))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_bytes(resp).await, data);
    assert!(!f.state.store.paths().report_input_path(&job_of(&f, &id)).exists());

    let after = stats(&f).await;
    assert_eq!(
        (
            &after["succeeded"],
            &after["failed"],
            &after["pending"],
            &after["people"]
        ),
        (&json!(0), &json!(1), &json!(1), &before["people"])
    );
}

async fn assert_open_report_consent_and_size_refusals(
    f: &Fixture,
    client: &str,
    id: &str,
    size: usize,
) {
    for body in [
        json!({ "size": size }).to_string(),
        json!({ "consent": false, "size": size }).to_string(),
        json!({ "consent": "true", "size": size }).to_string(),
        "not json".to_string(),
    ] {
        let (status, code) =
            error_code(send_from(f, client, post_open_report(id, &body)).await).await;
        assert_eq!(
            (status, code),
            (StatusCode::UNPROCESSABLE_ENTITY, json!("consent_required")),
            "{body}"
        );
    }
    let long = "é".repeat(501);
    let resp = send_from(
        f,
        client,
        post_open_report(id, &open_body(size, Some(&long))),
    )
    .await;
    assert_eq!(
        error_code(resp).await,
        (StatusCode::UNPROCESSABLE_ENTITY, json!("note_too_long"))
    );
    let resp = send_from(
        f,
        client,
        post_open_report(id, &open_body(size + 1, None)),
    )
    .await;
    assert_eq!(
        error_code(resp).await,
        (StatusCode::CONFLICT, json!("size_mismatch"))
    );
    assert!(
        job_of(f, id).open_report.is_none(),
        "nothing opened, no byte taken"
    );
}

#[tokio::test]
async fn open_report_start_refusals() {
    let f = setup_with(|c| c.trust_proxy = true);
    start_workers(&f);
    let client = "203.0.113.11";
    let (id, data) = done_from(&f, client).await;
    let size = data.len();

    assert_open_report_consent_and_size_refusals(&f, client, &id, size).await;

    let failed = run_from(&f, client, "fail", "failed").await;
    let resp = send_from(
        &f,
        client,
        post_open_report(&failed, &open_body(size, None)),
    )
    .await;
    assert_eq!(
        error_code(resp).await,
        (StatusCode::CONFLICT, json!("not_done"))
    );
    for unknown in ["zz".to_string(), "0".repeat(32)] {
        let resp = send_from(
            &f,
            client,
            post_open_report(&unknown, &open_body(size, None)),
        )
        .await;
        assert_eq!(
            error_code(resp).await,
            (StatusCode::NOT_FOUND, json!("not_found"))
        );
    }

    // 500 characters is the most a note may have; blank notes are dropped.
    let longest = format!("  {}  ", "é".repeat(500));
    let resp = send_from(
        &f,
        client,
        post_open_report(&id, &open_body(size, Some(&longest))),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    assert_eq!(
        job_of(&f, &id).open_report.unwrap().note,
        Some("é".repeat(500))
    );
    let resp = send_from(
        &f,
        client,
        post_open_report(&id, &open_body(size, Some("   "))),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(job_of(&f, &id).open_report.unwrap().note, None);
    // Only the failed job's own report: none of the refusals made one.
    assert_eq!(report_codes(&f).len(), 1);
}

#[tokio::test]
async fn open_report_start_again_resumes_the_upload() {
    let f = setup_with(|c| c.trust_proxy = true);
    start_workers(&f);
    let client = "203.0.113.12";
    let (id, data) = done_from(&f, client).await;
    let resp = send_from(
        &f,
        client,
        post_open_report(&id, &open_body(data.len(), None)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let resp = send_from(&f, client, patch_open_report(&id, 0, &data[..5])).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let resp = send_from(
        &f,
        client,
        post_open_report(&id, &open_body(data.len(), Some("x"))),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        body_json(resp).await["upload_url"],
        format!("/api/jobs/{id}/open-report/upload")
    );
    let resp = send_from(&f, client, head_open_report(&id)).await;
    assert_eq!(resp.headers()["upload-offset"], "5");
}

#[tokio::test]
async fn open_report_counts_toward_uploads_in_progress() {
    let f = setup_with(|c| c.trust_proxy = true);
    start_workers(&f);
    let client = "203.0.113.13";
    let (id, data) = done_from(&f, client).await;
    for _ in 0..2 {
        let resp = send_from(&f, client, post_job(&job_body("A.rvt", 10, 2026, 2025))).await;
        assert_eq!(resp.status(), StatusCode::CREATED);
    }
    let resp = send_from(
        &f,
        client,
        post_open_report(&id, &open_body(data.len(), None)),
    )
    .await;
    assert_eq!(
        error_code(resp).await,
        (StatusCode::TOO_MANY_REQUESTS, json!("uploads_in_progress"))
    );
}

#[tokio::test]
async fn open_report_needs_disk_budget_for_the_original() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(
        chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap(),
    ));
    let data = marker_bytes("ok", 2026);
    let mut state = common::test_state(dir.path(), clock.clone());
    let mut config = (*state.config).clone();
    config.trust_proxy = true;
    state.config = Arc::new(config);
    // Room for one job while it runs (input + output), and later for its output plus the
    // original sent again, but not for anything more.
    state.store = Arc::new(
        revit_downgrade_server::jobs::JobStore::new(dir.path().to_path_buf(), clock)
            .with_disk_budget(2 * data.len() as u64),
    );
    let f = Fixture {
        app: app(state.clone()),
        state,
        dir,
    };
    start_workers(&f);
    let (id, _) = done_from(&f, "203.0.113.14").await;
    // Another client's waiting upload takes 2 bytes.
    let resp = send_from(
        &f,
        "203.0.113.15",
        post_job(&job_body("B.rvt", 1, 2026, 2025)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let resp = send_from(
        &f,
        "203.0.113.14",
        post_open_report(&id, &open_body(data.len(), None)),
    )
    .await;
    assert_eq!(resp.headers()["retry-after"], "600");
    assert_eq!(
        error_code(resp).await,
        (StatusCode::SERVICE_UNAVAILABLE, json!("server_full"))
    );
}

async fn assert_open_report_incomplete(f: &Fixture, client: &str, id: &str, data: &[u8]) {
    let resp = send_from(f, client, finish_open_report(id)).await;
    assert_eq!(
        error_code(resp).await,
        (StatusCode::NOT_FOUND, json!("not_found"))
    );
    let resp = send_from(
        f,
        client,
        post_open_report(id, &open_body(data.len(), None)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let resp = send_from(f, client, patch_open_report(id, 0, &data[..3])).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let resp = send_from(f, client, finish_open_report(id)).await;
    assert_eq!(
        error_code(resp).await,
        (StatusCode::CONFLICT, json!("upload_incomplete"))
    );
    let resp = send_from(f, client, patch_open_report(id, 3, &data[3..])).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
}

async fn assert_open_report_size_mismatch(
    f: &Fixture,
    client: &str,
    id: &str,
    data: &[u8],
) -> std::path::PathBuf {
    let path = f.state.store.paths().report_input_path(&job_of(f, id));
    std::fs::write(&path, [data, b"extra"].concat()).unwrap();
    let resp = send_from(f, client, finish_open_report(id)).await;
    assert_eq!(
        error_code(resp).await,
        (StatusCode::CONFLICT, json!("size_mismatch"))
    );
    assert!(job_of(f, id).open_report.is_none());
    assert!(!path.exists());
    assert_eq!(stats(f).await["pending"], 0);
    path
}

#[tokio::test]
async fn open_report_finish_refusals() {
    let f = setup_with(|c| c.trust_proxy = true);
    start_workers(&f);
    let client = "203.0.113.16";
    let (id, data) = done_from(&f, client).await;
    assert_open_report_incomplete(&f, client, &id, &data).await;
    let path = assert_open_report_size_mismatch(&f, client, &id, &data).await;
    let resp = send_from(
        &f,
        client,
        post_open_report(&id, &open_body(data.len(), None)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let resp = send_from(&f, client, patch_open_report(&id, 0, &data)).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    // Saving fails (the reports directory is a file): the upload stays open for a retry.
    let reports = f.dir.path().join("reports");
    let _ = std::fs::remove_dir_all(&reports);
    std::fs::write(&reports, b"not a directory").unwrap();
    let resp = send_from(&f, client, finish_open_report(&id)).await;
    assert_eq!(
        error_code(resp).await,
        (StatusCode::INSUFFICIENT_STORAGE, json!("storage_error"))
    );
    assert!(job_of(&f, &id).open_report.is_some());
    assert!(path.is_file());
    assert_eq!(stats(&f).await["pending"], 0);
    std::fs::remove_file(&reports).unwrap();

    let (a, b) = tokio::join!(
        send_from(&f, client, finish_open_report(&id)),
        send_from(&f, client, finish_open_report(&id)),
    );
    let mut statuses = [a.status().as_u16(), b.status().as_u16()];
    statuses.sort();
    assert_eq!(statuses, [201, 409]);
    assert_eq!(report_codes(&f).len(), 1);
    let v = stats(&f).await;
    assert_eq!(
        (&v["succeeded"], &v["failed"], &v["pending"]),
        (&json!(0), &json!(1), &json!(1))
    );

    let resp = send_from(&f, client, finish_open_report(&id)).await;
    assert_eq!(
        error_code(resp).await,
        (StatusCode::CONFLICT, json!("already_reported"))
    );
    let resp = send_from(
        &f,
        client,
        post_open_report(&id, &open_body(data.len(), None)),
    )
    .await;
    assert_eq!(
        error_code(resp).await,
        (StatusCode::CONFLICT, json!("already_reported"))
    );
    let resp = send_from(&f, client, patch_open_report(&id, data.len(), b"x")).await;
    assert_eq!(
        error_code(resp).await,
        (StatusCode::CONFLICT, json!("upload_closed"))
    );
}

#[tokio::test]
async fn open_report_input_lost_at_finish_reopens_the_upload() {
    let f = setup_with(|c| c.trust_proxy = true);
    start_workers(&f);
    let client = "203.0.113.17";
    let (id, data) = done_from(&f, client).await;
    let open_and_send = || async {
        let resp = send_from(
            &f,
            client,
            post_open_report(&id, &open_body(data.len(), None)),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CREATED, "a fresh upload");
        let resp = send_from(&f, client, patch_open_report(&id, 0, &data)).await;
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    };
    open_and_send().await;
    // The job is still done: losing the file is a storage error, never "expired".
    std::fs::remove_file(f.state.store.paths().report_input_path(&job_of(&f, &id))).unwrap();
    let resp = send_from(&f, client, finish_open_report(&id)).await;
    assert_eq!(
        error_code(resp).await,
        (StatusCode::INSUFFICIENT_STORAGE, json!("storage_error"))
    );
    assert!(job_of(&f, &id).open_report.is_none());
    assert!(report_codes(&f).is_empty());
    assert_eq!(stats(&f).await["pending"], 0);

    // The retry starts from offset 0 and makes the report.
    open_and_send().await;
    let resp = send_from(&f, client, finish_open_report(&id)).await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    assert_eq!(report_codes(&f).len(), 1);
}

#[tokio::test]
async fn open_report_finish_on_an_expired_job_is_410() {
    let f = setup_with(|c| c.trust_proxy = true);
    start_workers(&f);
    let client = "203.0.113.21";
    let (id, data) = done_from(&f, client).await;
    let resp = send_from(
        &f,
        client,
        post_open_report(&id, &open_body(data.len(), None)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let resp = send_from(&f, client, patch_open_report(&id, 0, &data)).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let job_id = job_of(&f, &id).id;
    f.state.store.lifecycle().expire(&job_id, f.state.clock.now());
    let resp = send_from(&f, client, finish_open_report(&id)).await;
    assert_eq!(error_code(resp).await, (StatusCode::GONE, json!("expired")));
    assert!(report_codes(&f).is_empty());
    assert_eq!(stats(&f).await["pending"], 0);
}

#[tokio::test]
async fn open_report_allowed_while_the_client_has_a_conversion_running() {
    let f = setup_with(|c| c.trust_proxy = true);
    start_workers(&f);
    let client = "203.0.113.22";
    let (id, data) = done_from(&f, client).await;
    // A second conversion of the same client is running: it blocks a new job, not the report.
    let running = run_from(&f, client, "hang", "running").await;
    let resp = send_from(&f, client, post_job(&job_body("B.rvt", 10, 2026, 2025))).await;
    assert_eq!(error_code(resp).await.1, json!("active_job"));
    let code = report_unopenable(&f, client, &id, &data).await;
    assert!(report_codes(&f).contains(&code));
    let resp = send_from(&f, client, delete(&format!("/api/jobs/{running}"))).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn open_report_does_not_count_toward_the_hourly_limit() {
    let f = setup_with(|c| c.trust_proxy = true);
    start_workers(&f);
    let client = "203.0.113.18";
    let (id, data) = done_from(&f, client).await;
    report_unopenable(&f, client, &id, &data).await;
    // One job so far this hour: four more are allowed.
    for _ in 0..4 {
        let resp = send_from(&f, client, post_job(&job_body("A.rvt", 10, 2026, 2025))).await;
        assert_eq!(resp.status(), StatusCode::CREATED);
        let new = body_json(resp).await["job_id"]
            .as_str()
            .unwrap()
            .to_string();
        let resp = send_from(&f, client, delete(&format!("/api/jobs/{new}"))).await;
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    }
    let resp = send_from(&f, client, post_job(&job_body("A.rvt", 10, 2026, 2025))).await;
    assert_eq!(error_code(resp).await.1, json!("hourly_limit"));
}

#[tokio::test]
async fn open_report_saved_while_statistics_are_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("stats")).unwrap();
    let file = dir.path().join("stats").join("stats.json");
    std::fs::write(&file, "{").unwrap();
    let f = setup_in(dir, |c| c.trust_proxy = true);
    start_workers(&f);
    let client = "203.0.113.19";
    let (id, data) = done_from(&f, client).await;
    let code = report_unopenable(&f, client, &id, &data).await;
    assert!(
        f.dir
            .path()
            .join("reports")
            .join(&code)
            .join("input.rvt")
            .is_file()
    );
    assert_eq!(std::fs::read(&file).unwrap(), b"{");
}

#[tokio::test]
async fn open_report_upload_closed_while_a_report_is_being_written() {
    let f = setup_with(|c| c.trust_proxy = true);
    start_workers(&f);
    let client = "203.0.113.20";
    let (id, data) = done_from(&f, client).await;
    let resp = send_from(&f, client, patch_open_report(&id, 0, &data)).await;
    assert_eq!(
        error_code(resp).await,
        (StatusCode::NOT_FOUND, json!("not_found"))
    );
    let resp = send_from(
        &f,
        client,
        post_open_report(&id, &open_body(data.len(), None)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    // A finish in progress holds the report claim.
    let claimed = f.state.store.reports().claim_report(
        &id.parse().unwrap(),
        revit_downgrade_server::jobs::ReportKind::DoesNotOpen,
    );
    assert!(matches!(
        claimed,
        revit_downgrade_server::jobs::ReportClaim::Claimed(_)
    ));
    let resp = send_from(&f, client, patch_open_report(&id, 0, &data)).await;
    assert_eq!(
        error_code(resp).await,
        (StatusCode::CONFLICT, json!("upload_closed"))
    );
}

#[tokio::test]
async fn open_report_storage_error_keeps_the_job_done() {
    let f = setup_with(|c| c.trust_proxy = true);
    start_workers(&f);
    let client = "203.0.113.21";
    let (id, data) = done_from(&f, client).await;
    let resp = send_from(
        &f,
        client,
        post_open_report(&id, &open_body(data.len(), None)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let resp = send_from(&f, client, patch_open_report(&id, 0, &data[..4])).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let path = f.state.store.paths().report_input_path(&job_of(&f, &id));
    assert!(path.is_file());
    // A directory in place of the partial file makes the next write fail.
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir_all(&path).unwrap();
    let resp = send_from(&f, client, patch_open_report(&id, 4, &data[4..])).await;
    assert_eq!(
        error_code(resp).await,
        (StatusCode::INSUFFICIENT_STORAGE, json!("storage_error"))
    );
    let job = job_of(&f, &id);
    assert_eq!(job.state, revit_downgrade_server::model::JobState::Done);
    assert!(job.open_report.is_none());
    assert!(job.error.is_none());
    let resp = send(&f, get(&format!("/api/jobs/{id}/file"))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    // The user starts again.
    std::fs::remove_dir_all(&path).unwrap();
    let code = report_unopenable(&f, client, &id, &data).await;
    assert!(code.starts_with("R-"));
}

#[tokio::test]
async fn open_report_counts_survive_a_restart() {
    let f = setup_with(|c| c.trust_proxy = true);
    start_workers(&f);
    let client = "203.0.113.23";
    let (id, data) = done_from(&f, client).await;
    run_from(&f, client, "fail", "failed").await;
    wait_for_stat(&f, "failed", 1).await;
    let before = wait_for_stat(&f, "succeeded", 1).await;
    report_unopenable(&f, client, &id, &data).await;
    let after = stats(&f).await;
    assert_eq!(
        (
            &after["succeeded"],
            &after["failed"],
            &after["pending"],
            &after["people"]
        ),
        (&json!(0), &json!(2), &json!(2), &before["people"])
    );

    let Fixture { dir, .. } = f;
    revit_downgrade_server::cleanup::wipe_jobs_dir(dir.path()).unwrap();
    let f = setup_in(dir, |c| c.trust_proxy = true);
    assert_eq!(stats(&f).await, after);
}

#[tokio::test]
async fn refused_open_reports_leave_the_counts_alone() {
    let f = setup_with(|c| c.trust_proxy = true);
    start_workers(&f);
    let client = "203.0.113.24";
    let (id, data) = done_from(&f, client).await;
    let (expiring, _) = done_from(&f, client).await;
    let before = wait_for_stat(&f, "succeeded", 2).await;

    // Not the original: refused before any byte is taken.
    let resp = send_from(
        &f,
        client,
        post_open_report(&id, &open_body(data.len() + 7, None)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    assert_eq!(stats(&f).await, before);

    // Already reported.
    report_unopenable(&f, client, &id, &data).await;
    let reported = stats(&f).await;
    let resp = send_from(&f, client, finish_open_report(&id)).await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    let resp = send_from(
        &f,
        client,
        post_open_report(&id, &open_body(data.len(), None)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    assert_eq!(stats(&f).await, reported);

    // Expired, with its upload already sent.
    let resp = send_from(
        &f,
        client,
        post_open_report(&expiring, &open_body(data.len(), None)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let resp = send_from(&f, client, patch_open_report(&expiring, 0, &data)).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert!(
        f.state
            .store
            .lifecycle().expire(&expiring.parse().unwrap(), f.state.clock.now())
    );
    let resp = send_from(&f, client, finish_open_report(&expiring)).await;
    assert_eq!(resp.status(), StatusCode::GONE);
    let resp = send_from(
        &f,
        client,
        post_open_report(&expiring, &open_body(data.len(), None)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::GONE);
    assert_eq!(stats(&f).await, reported);
    assert_eq!(report_codes(&f).len(), 1);
}

// Deleting a kept file.

fn report_uri(id: &str) -> String {
    format!("/api/jobs/{id}/report")
}

async fn job_json(f: &Fixture, id: &str) -> Value {
    body_json(send(f, get(&format!("/api/jobs/{id}"))).await).await
}

/// The report of a failed job and its directory.
async fn report_of(f: &Fixture, id: &str) -> (String, std::path::PathBuf) {
    let code = job_json(f, id).await["report_code"]
        .as_str()
        .unwrap()
        .to_string();
    let dir = f.dir.path().join("reports").join(&code);
    (code, dir)
}

/// Keeps a report from being deleted while the returned file is open.
fn lock_report(dir: &std::path::Path) -> std::fs::File {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(dir.join("input.rvt"))
            .unwrap()
    }
    #[cfg(not(windows))]
    {
        // A file in the place of the directory cannot be removed as one.
        std::fs::remove_dir_all(dir).unwrap();
        std::fs::write(dir, b"").unwrap();
        std::fs::File::open(dir).unwrap()
    }
}

#[tokio::test]
async fn deleting_a_report_removes_it_and_lowers_pending_only() {
    let f = setup();
    start_workers(&f);
    let id = run_from(&f, "203.0.113.1", "fail", "failed").await;
    let (_, dir) = report_of(&f, &id).await;
    assert!(dir.is_dir());
    let resp = send(&f, delete(&report_uri(&id))).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert!(!dir.exists());
    let v = stats(&f).await;
    assert_eq!(
        (&v["failed"], &v["pending"], &v["fixed"]),
        (&json!(1), &json!(0), &json!(0))
    );
    let v = job_json(&f, &id).await;
    assert_eq!(v["report_deleted"], true);
    assert_eq!(v["state"], "failed");

    // A second tab gets the same answer, and nothing moves.
    let resp = send(&f, delete(&report_uri(&id))).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert_eq!(stats(&f).await["pending"], 0);
}

#[tokio::test]
async fn a_fixed_marker_is_counted_before_the_user_deletes_the_report() {
    let f = setup();
    start_workers(&f);
    let id = run_from(&f, "203.0.113.1", "fail", "failed").await;
    let (_, dir) = report_of(&f, &id).await;
    std::fs::write(dir.join("FIXED.md"), b"opened in Revit").unwrap();
    let resp = send(&f, delete(&report_uri(&id))).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert!(!dir.exists());
    let v = stats(&f).await;
    assert_eq!(
        (&v["failed"], &v["pending"], &v["fixed"]),
        (&json!(0), &json!(0), &json!(1))
    );
}

#[tokio::test]
async fn deleting_a_report_that_is_already_gone_succeeds() {
    let f = setup();
    start_workers(&f);
    let id = run_from(&f, "203.0.113.1", "fail", "failed").await;
    let (_, dir) = report_of(&f, &id).await;
    std::fs::remove_dir_all(&dir).unwrap();
    let resp = send(&f, delete(&report_uri(&id))).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert_eq!(stats(&f).await["pending"], 0);
    assert_eq!(job_json(&f, &id).await["report_deleted"], true);
}

#[tokio::test]
async fn deleting_a_report_of_an_unknown_or_expired_job_is_refused() {
    let f = setup();
    start_workers(&f);
    let resp = send(&f, delete(&report_uri("zz"))).await;
    assert_eq!(
        error_code(resp).await,
        (StatusCode::NOT_FOUND, json!("not_found"))
    );
    let resp = send(&f, delete(&report_uri(&"0".repeat(32)))).await;
    assert_eq!(
        error_code(resp).await,
        (StatusCode::NOT_FOUND, json!("not_found"))
    );

    let id = run_from(&f, "203.0.113.1", "fail", "failed").await;
    let (_, dir) = report_of(&f, &id).await;
    let now = f.state.clock.now();
    f.state.store.lifecycle().expire(&id.parse().unwrap(), now);
    let resp = send(&f, delete(&report_uri(&id))).await;
    assert_eq!(error_code(resp).await, (StatusCode::GONE, json!("expired")));
    assert!(dir.is_dir());
    assert_eq!(stats(&f).await["pending"], 1);
}

#[tokio::test]
async fn only_the_job_that_made_a_report_can_delete_it() {
    let f = setup_with(|c| c.trust_proxy = true);
    start_workers(&f);
    let first = run_from(&f, "203.0.113.1", "fail", "failed").await;
    let second = run_from(&f, "203.0.113.2", "fail", "failed").await;
    let refused = run_from(&f, "203.0.113.3", "refuse", "failed").await;
    let (_, dir) = report_of(&f, &first).await;
    for id in [&second, &refused] {
        let resp = send(&f, delete(&report_uri(id))).await;
        assert_eq!(
            error_code(resp).await,
            (StatusCode::CONFLICT, json!("not_report_owner"))
        );
    }
    assert!(dir.is_dir());
    assert_eq!(stats(&f).await["pending"], 1);
}

#[tokio::test]
async fn a_report_that_cannot_be_deleted_changes_nothing() {
    let f = setup();
    start_workers(&f);
    let id = run_from(&f, "203.0.113.1", "fail", "failed").await;
    let (_, dir) = report_of(&f, &id).await;
    let lock = lock_report(&dir);
    let resp = send(&f, delete(&report_uri(&id))).await;
    assert_eq!(
        error_code(resp).await,
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            json!("report_delete_failed")
        )
    );
    assert_eq!(stats(&f).await["pending"], 1);
    assert_eq!(job_json(&f, &id).await["report_deleted"], false);

    // The same through the job: it stays, and the visitor can try again.
    let resp = send(&f, delete(&format!("/api/jobs/{id}"))).await;
    assert_eq!(
        error_code(resp).await,
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            json!("report_delete_failed")
        )
    );
    assert_eq!(job_json(&f, &id).await["state"], "failed");
    drop(lock);
}

#[tokio::test]
async fn deleting_a_failed_job_deletes_its_own_report() {
    let f = setup();
    start_workers(&f);
    let id = run_from(&f, "203.0.113.1", "fail", "failed").await;
    let (_, dir) = report_of(&f, &id).await;
    let resp = send(&f, delete(&format!("/api/jobs/{id}"))).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert!(!dir.exists());
    let v = stats(&f).await;
    assert_eq!((&v["failed"], &v["pending"]), (&json!(1), &json!(0)));
}

#[tokio::test]
async fn deleting_a_job_leaves_the_report_of_another_job() {
    let f = setup_with(|c| c.trust_proxy = true);
    start_workers(&f);
    let first = run_from(&f, "203.0.113.1", "fail", "failed").await;
    let second = run_from(&f, "203.0.113.2", "fail", "failed").await;
    let (_, dir) = report_of(&f, &first).await;
    let resp = send(&f, delete(&format!("/api/jobs/{second}"))).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert!(dir.is_dir());
    assert_eq!(stats(&f).await["pending"], 1);
    assert_eq!(
        send(&f, get(&format!("/api/jobs/{second}"))).await.status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn a_report_of_1_gib_is_deleted_within_2_seconds() {
    let f = setup();
    start_workers(&f);
    let id = run_from(&f, "203.0.113.1", "fail", "failed").await;
    let (_, dir) = report_of(&f, &id).await;
    let file = std::fs::File::options()
        .write(true)
        .open(dir.join("input.rvt"))
        .unwrap();
    file.set_len(1 << 30).unwrap();
    drop(file);
    let started = std::time::Instant::now();
    let resp = send(&f, delete(&report_uri(&id))).await;
    let took = started.elapsed();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert!(took < Duration::from_secs(2), "took {took:?}");
    assert!(!dir.exists());
}

fn post_confirm(id: &str, body: &str) -> Request<Body> {
    Request::builder()
        .method(Method::POST)
        .uri(format!("/api/jobs/{id}/confirm"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn error_lines(f: &Fixture) -> Vec<Value> {
    std::fs::read_to_string(f.dir.path().join("errors").join("errors.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn zero_stats(f: &Fixture) -> Value {
    let since = f.state.clock.now().format("%Y-%m-%d").to_string();
    json!({"since": since, "people": 0, "succeeded": 0, "failed": 0, "pending": 0, "fixed": 0})
}

#[tokio::test]
async fn an_unreadable_file_waits_for_a_check_and_counts_nothing() {
    for (mode, incomplete) in [("unreadable", false), ("incomplete", true)] {
        let f = setup();
        start_workers(&f);
        let id = run_from(&f, "203.0.113.1", mode, "needs_check").await;
        let v = body_json(send(&f, get(&format!("/api/jobs/{id}"))).await).await;
        assert_eq!(v["incomplete"], incomplete, "{mode}");
        assert_eq!(v["confirmed_opens_in_revit"], false);
        assert_eq!(v["error"], Value::Null);
        assert_eq!(v["report_code"], Value::Null);
        assert_eq!(v["result"], Value::Null);
        assert!(v["expires_at"].is_string());
        // The file stays in the job for a confirmed conversion; nothing is kept or counted.
        let job = job_of(&f, &id);
        assert!(f.state.store.paths().input_path(&job).is_file());
        assert!(report_codes(&f).is_empty());
        assert_eq!(stats(&f).await, zero_stats(&f));
        let lines = error_lines(&f);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["kind"], "needs_check");
        assert_eq!(lines[0]["exit_code"], 4);
        assert_eq!(lines[0]["report"], Value::Null);
        assert!(lines[0].get("confirmed_opens_in_revit").is_none());
        assert_eq!(
            lines[0]["message"]
                .as_str()
                .unwrap()
                .contains("file appears incomplete"),
            incomplete
        );
    }
}

#[tokio::test]
async fn a_confirmed_file_that_still_fails_is_kept_and_counted() {
    let f = setup();
    start_workers(&f);
    let id = run_from(&f, "203.0.113.1", "unreadable", "needs_check").await;
    let resp = send_from(
        &f,
        "203.0.113.1",
        post_confirm(&id, r#"{"opens_in_revit":true}"#),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let v = wait_for_state(&f, &id, "failed").await;
    assert_eq!(v["error"]["kind"], "corrupt");
    assert_eq!(v["confirmed_opens_in_revit"], true);
    assert_eq!(v["incomplete"], false);
    let code = v["report_code"].as_str().unwrap().to_string();
    assert_eq!(v["report_owned"], true);
    let meta: Value = serde_json::from_slice(
        &std::fs::read(f.dir.path().join("reports").join(&code).join("meta.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(meta["confirmed_opens_in_revit"], true);
    assert_eq!(meta["error_kind"], "corrupt");
    let s = wait_for_stat(&f, "failed", 1).await;
    assert_eq!((&s["pending"], &s["people"]), (&json!(1), &json!(1)));
    let lines = error_lines(&f);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[1]["kind"], "corrupt");
    assert_eq!(lines[1]["report"], json!(code));
    assert_eq!(lines[1]["confirmed_opens_in_revit"], true);
    // Confirming again is refused: the job no longer waits for a check.
    let resp = send(&f, post_confirm(&id, r#"{"opens_in_revit":true}"#)).await;
    assert_eq!(
        error_code(resp).await,
        (StatusCode::CONFLICT, json!("not_needs_check"))
    );
}

#[tokio::test]
async fn a_confirmed_file_that_converts_is_a_success() {
    let f = setup();
    start_workers(&f);
    let id = run_from(&f, "203.0.113.1", "probe-corrupt", "needs_check").await;
    let resp = send(&f, post_confirm(&id, r#"{"opens_in_revit":true}"#)).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let v = wait_for_state(&f, &id, "done").await;
    assert_eq!(v["confirmed_opens_in_revit"], true);
    let s = wait_for_stat(&f, "succeeded", 1).await;
    assert_eq!((&s["failed"], &s["pending"]), (&json!(0), &json!(0)));
    assert!(report_codes(&f).is_empty());
}

#[tokio::test]
async fn leaving_a_file_that_needs_a_check_counts_nothing() {
    let f = setup();
    start_workers(&f);
    let id = run_from(&f, "203.0.113.1", "unreadable", "needs_check").await;
    let dir = f.state.store.paths().job_dir(&job_of(&f, &id));
    let resp = send(&f, delete(&format!("/api/jobs/{id}"))).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert!(!dir.exists());
    let resp = send(&f, get(&format!("/api/jobs/{id}"))).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert_eq!(stats(&f).await, zero_stats(&f));
    assert!(report_codes(&f).is_empty());
    // A new file can be sent right away.
    run_from(&f, "203.0.113.1", "ok", "done").await;
}

#[tokio::test]
async fn confirm_refusals() {
    let f = setup();
    start_workers(&f);
    let id = run_from(&f, "203.0.113.1", "unreadable", "needs_check").await;
    for body in [r#"{"opens_in_revit":false}"#, "{}", "nope"] {
        let resp = send(&f, post_confirm(&id, body)).await;
        assert_eq!(
            error_code(resp).await,
            (StatusCode::BAD_REQUEST, json!("bad_request")),
            "{body}"
        );
    }
    assert_eq!(
        job_of(&f, &id).state,
        revit_downgrade_server::model::JobState::NeedsCheck
    );
    let resp = send(
        &f,
        post_confirm(&JobId::random().to_string(), r#"{"opens_in_revit":true}"#),
    )
    .await;
    assert_eq!(error_code(resp).await.0, StatusCode::NOT_FOUND);
    let resp = send(&f, post_confirm("not-an-id", r#"{"opens_in_revit":true}"#)).await;
    assert_eq!(error_code(resp).await.0, StatusCode::NOT_FOUND);
    let done = run_from(&f, "203.0.113.2", "ok", "done").await;
    let resp = send(&f, post_confirm(&done, r#"{"opens_in_revit":true}"#)).await;
    assert_eq!(
        error_code(resp).await,
        (StatusCode::CONFLICT, json!("not_needs_check"))
    );
}
