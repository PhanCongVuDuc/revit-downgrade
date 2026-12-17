use super::retention::dir_size;
use super::storage::{CODE_ALPHABET, new_report_dir};
use super::*;
use crate::clock::{Clock, ManualClock};
use crate::jobs::{Job, JobStore, NewJob};
use crate::model::{ErrorKind, FileKind};
use chrono::SecondsFormat;
use std::sync::Arc;

fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000, 0).unwrap()
}

fn fake_report(reports: &Reports, code: &str, age: Duration, bytes: usize) {
    let dir = reports.dir().join(code);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("input.rvt"), vec![0u8; bytes]).unwrap();
    let meta = serde_json::json!({
        "engine_version": "e",
        "error_kind": "failed",
        "failed_at": (now() - age).to_rfc3339_opts(SecondsFormat::Secs, true),
        "kind": "rvt",
        "size": bytes,
    });
    fs::write(dir.join("meta.json"), serde_json::to_vec(&meta).unwrap()).unwrap();
}

fn exists(reports: &Reports, code: &str) -> bool {
    reports.dir().join(code).is_dir()
}

#[test]
fn reports_over_cap_drop_oldest() {
    let d = tempfile::tempdir().unwrap();
    let r = Reports::with_limits(d.path().to_path_buf(), 2500, Duration::days(30));
    fake_report(&r, "R-OLDEST", Duration::days(3), 1000);
    fake_report(&r, "R-MIDDLE", Duration::days(2), 1000);
    fake_report(&r, "R-NEWEST", Duration::days(1), 1000);
    r.enforce(now());
    assert!(!exists(&r, "R-OLDEST"));
    assert!(exists(&r, "R-MIDDLE"));
    assert!(exists(&r, "R-NEWEST"));
}

#[test]
fn reports_older_than_7_days_removed() {
    let d = tempfile::tempdir().unwrap();
    let r = Reports::new(d.path().to_path_buf());
    fake_report(&r, "R-STALE0", Duration::days(7) + Duration::seconds(1), 10);
    fake_report(&r, "R-EDGE00", Duration::days(7), 10);
    fake_report(&r, "R-FRESH0", Duration::days(1), 10);
    r.enforce(now());
    assert!(!exists(&r, "R-STALE0"));
    assert!(exists(&r, "R-EDGE00"));
    assert!(exists(&r, "R-FRESH0"));
}

#[test]
fn report_without_meta_uses_directory_age() {
    let d = tempfile::tempdir().unwrap();
    let r = Reports::new(d.path().to_path_buf());
    fs::create_dir_all(d.path().join("R-NOMETA")).unwrap();
    r.enforce(Utc::now() + Duration::days(8));
    assert!(!exists(&r, "R-NOMETA"));
}

fn failed_job(dir: &Path) -> (JobStore, Job) {
    let clock = Arc::new(ManualClock::new(now()));
    let store = JobStore::new(dir.to_path_buf(), clock);
    let req = NewJob {
        name: "Secret Name.rvt".into(),
        size: 5,
        kind: FileKind::Rvt,
        year: 2026,
        target: 2025,
    };
    let ip = "203.0.113.77".parse().unwrap();
    let job = store.create(req, ip, &[(2026, 2025)]).unwrap();
    fs::write(store.paths().input_path(&job), b"12345").unwrap();
    fs::write(store.paths().log_path(&job), b"{}\n").unwrap();
    store.uploads().mark_uploaded(&job.id);
    store.registry().take_next().unwrap();
    let job = store.get(&job.id).unwrap();
    (store, job)
}

#[test]
fn meta_json_has_no_name_or_ip() {
    let d = tempfile::tempdir().unwrap();
    let (store, job) = failed_job(d.path());
    let r = Reports::new(d.path().join("reports"));
    let input_path = store.paths().input_path(&job);
    let log_path = store.paths().log_path(&job);
    let code = r
        .create(&ReportSaveRequest {
            job: &job,
            input_path: &input_path,
            log_path: &log_path,
            engine_version: "engine 1.2.3",
            kind: ErrorKind::Corrupt,
            now: store_now(),
        })
        .unwrap();
    let text = fs::read_to_string(r.dir().join(&code).join("meta.json")).unwrap();
    assert!(!text.contains("Secret"));
    assert!(!text.contains("203.0.113.77"));
    assert!(!text.contains(&job.id.to_string()));
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    let mut keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "engine_version",
            "error_kind",
            "failed_at",
            "kind",
            "report_type",
            "size",
            "target",
            "year"
        ]
    );
    assert_eq!(v["report_type"], "failed");
    assert_eq!(v["engine_version"], "engine 1.2.3");
    assert_eq!(v["error_kind"], "corrupt");
    assert_eq!(v["failed_at"], "2027-01-15T08:00:00Z");
    assert_eq!(v["size"], 5);
    assert_eq!(v["year"], 2026);
    assert_eq!(v["target"], 2025);
    assert_eq!(
        fs::read(r.dir().join(&code).join("input.rvt")).unwrap(),
        b"12345"
    );
    assert!(!input_path.exists());
    assert!(!log_path.exists());
}

fn store_now() -> DateTime<Utc> {
    ManualClock::new(now()).now()
}

#[test]
fn code_uses_crockford_alphabet() {
    let d = tempfile::tempdir().unwrap();
    let r = Reports::new(d.path().to_path_buf());
    for _ in 0..50 {
        let (code, dir) = new_report_dir(r.dir()).unwrap();
        assert_eq!(code.len(), 8);
        let tail = code.strip_prefix("R-").unwrap();
        assert!(tail.bytes().all(|b| CODE_ALPHABET.contains(&b)), "{code}");
        assert!(dir.is_dir());
    }
}

#[test]
fn create_without_log_still_works() {
    let d = tempfile::tempdir().unwrap();
    let (store, job) = failed_job(d.path());
    let input_path = store.paths().input_path(&job);
    let log_path = store.paths().log_path(&job);
    fs::remove_file(&log_path).unwrap();
    let r = Reports::new(d.path().join("reports"));
    let code = r
        .create(&ReportSaveRequest {
            job: &job,
            input_path: &input_path,
            log_path: &log_path,
            engine_version: "e",
            kind: ErrorKind::Failed,
            now: now(),
        })
        .unwrap();
    assert!(!r.dir().join(&code).join("log.jsonl").exists());
    assert!(r.dir().join(&code).join("input.rvt").is_file());
}

#[test]
fn create_missing_input_leaves_nothing_behind() {
    let d = tempfile::tempdir().unwrap();
    let (store, job) = failed_job(d.path());
    let input_path = store.paths().input_path(&job);
    let log_path = store.paths().log_path(&job);
    fs::remove_file(&input_path).unwrap();
    let r = Reports::new(d.path().join("reports"));
    let err = r
        .create(&ReportSaveRequest {
            job: &job,
            input_path: &input_path,
            log_path: &log_path,
            engine_version: "e",
            kind: ErrorKind::Failed,
            now: now(),
        })
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
    assert_eq!(fs::read_dir(r.dir()).unwrap().count(), 0);
}

fn done_job_with_files(dir: &Path) -> (JobStore, Job, PathBuf) {
    let clock = Arc::new(ManualClock::new(now()));
    let store = JobStore::new(dir.to_path_buf(), clock);
    let req = NewJob {
        name: "Secret Name.rvt".into(),
        size: 5,
        kind: FileKind::Rvt,
        year: 2026,
        target: 2024,
    };
    let ip = "203.0.113.77".parse().unwrap();
    let job = store.create(req, ip, &[(2026, 2024)]).unwrap();
    fs::write(store.paths().input_path(&job), b"12345").unwrap();
    store.uploads().mark_uploaded(&job.id);
    store.registry().take_next().unwrap();
    fs::remove_file(store.paths().input_path(&job)).unwrap();
    fs::write(store.paths().output_path(&job), b"converted").unwrap();
    fs::write(store.paths().log_path(&job), b"{}\n").unwrap();
    store.registry().finish_done(&job.id, Vec::new(), 9);
    let job = store.get(&job.id).unwrap();
    let report_input = store.paths().job_dir(&job).join("report-input.rvt");
    fs::write(&report_input, b"12345").unwrap();
    (store, job, report_input)
}

fn unopenable(
    r: &Reports,
    store: &JobStore,
    job: &Job,
    report_input: &Path,
    note: Option<&str>,
) -> io::Result<String> {
    let output_path = store.paths().output_path(job);
    let log_path = store.paths().log_path(job);
    r.create_unopenable(&UnopenableReportSaveRequest {
        job,
        report_input,
        output_path: &output_path,
        log_path: &log_path,
        note,
        engine_version: "engine 1.2.3",
        done_at: job.finished_at.unwrap(),
        now: now() + Duration::minutes(40),
    })
}

#[test]
fn unopenable_moves_input_and_copies_output_and_log() {
    let d = tempfile::tempdir().unwrap();
    let (store, job, report_input) = done_job_with_files(d.path());
    let r = Reports::new(d.path().join("reports"));
    let code = unopenable(&r, &store, &job, &report_input, Some("Revit says corrupt")).unwrap();
    let dir = r.dir().join(&code);
    assert_eq!(fs::read(dir.join("input.rvt")).unwrap(), b"12345");
    assert!(!report_input.exists(), "the re-uploaded original is moved");
    assert_eq!(fs::read(dir.join("output.rvt")).unwrap(), b"converted");
    assert_eq!(
        fs::read(store.paths().output_path(&job)).unwrap(),
        b"converted",
        "the converted file stays downloadable"
    );
    assert_eq!(fs::read(dir.join("log.jsonl")).unwrap(), b"{}\n");
    assert!(store.paths().log_path(&job).exists());
}

#[test]
fn unopenable_meta_names_its_type_and_holds_no_name_or_ip() {
    let d = tempfile::tempdir().unwrap();
    let (store, job, report_input) = done_job_with_files(d.path());
    let r = Reports::new(d.path().join("reports"));
    let code = unopenable(&r, &store, &job, &report_input, Some("Revit says corrupt")).unwrap();
    let text = fs::read_to_string(r.dir().join(&code).join("meta.json")).unwrap();
    assert!(!text.contains("Secret"));
    assert!(!text.contains("203.0.113.77"));
    assert!(!text.contains(&job.id.to_string()));
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    let mut keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "done_at",
            "engine_version",
            "kind",
            "note",
            "report_type",
            "reported_at",
            "size",
            "target",
            "year"
        ]
    );
    assert_eq!(v["report_type"], "does_not_open");
    assert_eq!(v["engine_version"], "engine 1.2.3");
    assert_eq!(v["kind"], "rvt");
    assert_eq!(v["size"], 5);
    assert_eq!(v["year"], 2026);
    assert_eq!(v["target"], 2024);
    assert_eq!(v["done_at"], "2027-01-15T08:00:00Z");
    assert_eq!(v["reported_at"], "2027-01-15T08:40:00Z");
    assert_eq!(v["note"], "Revit says corrupt");
}

#[test]
fn unopenable_without_output_log_or_note_still_works() {
    let d = tempfile::tempdir().unwrap();
    let (store, job, report_input) = done_job_with_files(d.path());
    fs::remove_file(store.paths().output_path(&job)).unwrap();
    fs::remove_file(store.paths().log_path(&job)).unwrap();
    let r = Reports::new(d.path().join("reports"));
    let code = unopenable(&r, &store, &job, &report_input, None).unwrap();
    let dir = r.dir().join(&code);
    assert!(dir.join("input.rvt").is_file());
    assert!(!dir.join("output.rvt").exists());
    assert!(!dir.join("log.jsonl").exists());
    let v: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("meta.json")).unwrap()).unwrap();
    assert!(v.get("note").is_none());
}

#[test]
fn unopenable_missing_input_leaves_nothing_behind() {
    let d = tempfile::tempdir().unwrap();
    let (store, job, report_input) = done_job_with_files(d.path());
    fs::remove_file(&report_input).unwrap();
    let r = Reports::new(d.path().join("reports"));
    let err = unopenable(&r, &store, &job, &report_input, None).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
    assert_eq!(fs::read_dir(r.dir()).unwrap().count(), 0);
}

#[test]
fn unopenable_failed_copy_keeps_the_original_for_a_retry() {
    let d = tempfile::tempdir().unwrap();
    let (store, job, report_input) = done_job_with_files(d.path());
    fs::remove_file(store.paths().output_path(&job)).unwrap();
    fs::create_dir(store.paths().output_path(&job)).unwrap();
    let r = Reports::new(d.path().join("reports"));
    let err = unopenable(&r, &store, &job, &report_input, None).unwrap_err();
    assert_ne!(err.kind(), io::ErrorKind::NotFound);
    assert_eq!(fs::read(&report_input).unwrap(), b"12345");
    assert_eq!(fs::read_dir(r.dir()).unwrap().count(), 0);
}

#[test]
fn size_cap_counts_the_copied_output() {
    let d = tempfile::tempdir().unwrap();
    let (store, job, report_input) = done_job_with_files(d.path());
    let r = Reports::new(d.path().join("reports"));
    let code = unopenable(&r, &store, &job, &report_input, None).unwrap();
    let dir = r.dir().join(&code);
    let size = dir_size(&dir);
    let without_output = size - fs::metadata(dir.join("output.rvt")).unwrap().len();
    let r = Reports::with_limits(r.dir().to_path_buf(), without_output, Duration::days(30));
    r.enforce(now());
    assert!(!exists(&r, &code));
}

#[test]
fn unopenable_report_age_comes_from_reported_at() {
    let d = tempfile::tempdir().unwrap();
    let (store, job, report_input) = done_job_with_files(d.path());
    let r = Reports::new(d.path().join("reports"));
    let code = unopenable(&r, &store, &job, &report_input, None).unwrap();
    let reported = now() + Duration::minutes(40);
    r.enforce(reported + Duration::days(6));
    assert!(exists(&r, &code));
    r.enforce(reported + Duration::days(8));
    assert!(!exists(&r, &code));
}

#[test]
fn old_failure_report_without_type_keeps_its_age() {
    let d = tempfile::tempdir().unwrap();
    let r = Reports::new(d.path().to_path_buf());
    fake_report(&r, "R-OLDFMT", Duration::days(8), 10);
    fake_report(&r, "R-NEWFMT", Duration::days(6), 10);
    r.enforce(now());
    assert!(!exists(&r, "R-OLDFMT"));
    assert!(exists(&r, "R-NEWFMT"));
}

#[test]
fn remove_deletes_a_report_and_a_missing_one_is_fine() {
    let d = tempfile::tempdir().unwrap();
    let r = Reports::new(d.path().to_path_buf());
    fake_report(&r, "R-AAAAAA", Duration::days(1), 10);
    assert!(r.exists("R-AAAAAA"));
    r.remove("R-AAAAAA").unwrap();
    assert!(!r.exists("R-AAAAAA"));
    r.remove("R-AAAAAA").unwrap();
}

#[test]
fn remove_reports_what_it_could_not_delete() {
    let d = tempfile::tempdir().unwrap();
    let r = Reports::new(d.path().to_path_buf());
    fs::write(d.path().join("R-AAAAAA"), b"").unwrap();
    assert!(r.remove("R-AAAAAA").is_err());
}

#[test]
fn the_fixed_marker_is_a_file_in_the_report() {
    let d = tempfile::tempdir().unwrap();
    let r = Reports::new(d.path().to_path_buf());
    fake_report(&r, "R-AAAAAA", Duration::days(1), 10);
    assert!(!r.has_fixed_marker("R-AAAAAA"));
    fs::write(d.path().join("R-AAAAAA").join("FIXED.md"), b"ok").unwrap();
    assert!(r.has_fixed_marker("R-AAAAAA"));
    assert!(!r.has_fixed_marker("R-MISSNG"));
}

fn tracked(d: &Path, r: &Reports, code: &str, age: Duration) -> Stats {
    let stats = Stats::open(d.join("stats"), now());
    fake_report(r, code, age, 10);
    stats.record_failure_kept("203.0.113.7".parse().unwrap(), None, 2024, code, &[]);
    stats
}

#[test]
fn retain_counts_a_marker_before_the_report_is_deleted() {
    let d = tempfile::tempdir().unwrap();
    let r = Reports::new(d.path().join("reports"));
    let stats = tracked(d.path(), &r, "R-AAAAAA", Duration::days(8));
    fs::write(r.dir().join("R-AAAAAA").join("FIXED.md"), b"ok").unwrap();
    r.retain(&stats, now());
    assert!(!exists(&r, "R-AAAAAA"));
    let snap = stats.snapshot().unwrap();
    assert_eq!((snap.failed, snap.pending, snap.fixed), (0, 0, 1));
    assert!(stats.tracked_reports().is_empty());
}

#[test]
fn retain_forgets_a_report_gone_by_hand_or_by_age() {
    let d = tempfile::tempdir().unwrap();
    let r = Reports::new(d.path().join("reports"));
    let stats = tracked(d.path(), &r, "R-AAAAAA", Duration::days(8));
    fake_report(&r, "R-BBBBBB", Duration::days(1), 10);
    stats.record_failure_kept("203.0.113.7".parse().unwrap(), None, 2024, "R-BBBBBB", &[]);
    fs::remove_dir_all(r.dir().join("R-BBBBBB")).unwrap();
    r.retain(&stats, now());
    let snap = stats.snapshot().unwrap();
    assert_eq!((snap.failed, snap.pending, snap.fixed), (2, 0, 0));
}
