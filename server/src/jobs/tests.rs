use super::types::disk_use;
use super::*;
use crate::clock::{Clock, ManualClock};
use crate::model::{DomainError, DroppedElement, ErrorKind, ErrorStatus, FileKind, JobState};
use std::time::Duration;

const GIB: u64 = 1 << 30;

fn pairs() -> Vec<(u16, u16)> {
    vec![(2026, 2025), (2026, 2024), (2025, 2024)]
}

fn setup() -> (JobStore, Arc<ManualClock>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(
        chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap(),
    ));
    let store = JobStore::new(dir.path().to_path_buf(), clock.clone());
    (store, clock, dir)
}

fn req() -> NewJob {
    NewJob {
        name: "House.rvt".into(),
        size: 1000,
        kind: FileKind::Rvt,
        year: 2026,
        target: 2024,
    }
}

fn ip(n: u8) -> IpAddr {
    IpAddr::from([10, 0, 0, n])
}

fn err_of(r: Result<Job, DomainError>) -> (ErrorStatus, &'static str, Option<u64>) {
    let e = r.expect_err("expected an error");
    (e.status, e.code, e.retry_after_s)
}

#[test]
fn job_id_is_32_lowercase_hex_and_parses() {
    let a = JobId::random();
    assert_eq!(a.to_string().len(), 32);
    assert_eq!(a.to_string().parse::<JobId>().unwrap(), a);
    assert_ne!(a, JobId::random());
    assert!("ABCDEF0123456789abcdef0123456789".parse::<JobId>().is_err());
    assert!("abc".parse::<JobId>().is_err());
    assert!("../../etc/passwd/../../../xxxxxx".parse::<JobId>().is_err());
    assert!("0123456789abcdef0123456789abcdeg".parse::<JobId>().is_err());
}

#[test]
fn create_makes_dir_and_waits_for_upload() {
    let (s, _c, d) = setup();
    let j = s.create(req(), ip(1), &pairs()).unwrap();
    assert_eq!(j.state, JobState::WaitingUpload);
    assert!(d.path().join("jobs").join(j.id.to_string()).is_dir());
    assert!(s.paths().input_path(&j).ends_with(format!("{}/in.rvt", j.id)));
    assert!(s.paths().output_path(&j).ends_with(format!("{}/out.rvt", j.id)));
    assert!(s.paths().log_path(&j).ends_with(format!("{}/log.jsonl", j.id)));
    s.remove(&j.id);
    assert!(!s.paths().job_dir(&j).exists());
    assert!(s.get(&j.id).is_none());
}

#[test]
fn create_rejects_over_1gib() {
    let (s, _c, _d) = setup();
    let mut r = req();
    r.size = GIB + 1;
    assert_eq!(
        err_of(s.create(r, ip(1), &pairs())),
        (ErrorStatus::PayloadTooLarge, "too_large", None)
    );
    let mut r = req();
    r.size = GIB;
    assert!(s.create(r, ip(1), &pairs()).is_ok());
}

#[test]
fn create_rejects_bad_kind() {
    let (s, _c, _d) = setup();
    let mut r = req();
    r.kind = FileKind::Rfa;
    assert_eq!(
        err_of(s.create(r, ip(1), &pairs())),
        (ErrorStatus::UnprocessableEntity, "bad_kind", None)
    );
    let mut r = req();
    r.name = "notes.txt".into();
    assert_eq!(err_of(s.create(r, ip(1), &pairs())).1, "bad_kind");
}

#[test]
fn create_rejects_unsupported_pair() {
    let (s, _c, _d) = setup();
    let mut r = req();
    r.target = 2023;
    assert_eq!(
        err_of(s.create(r, ip(1), &pairs())),
        (ErrorStatus::UnprocessableEntity, "unsupported_pair", None)
    );
}

#[test]
fn sixth_job_in_hour_is_429_with_retry_after() {
    let (s, c, _d) = setup();
    for _ in 0..5 {
        let j = s.create(req(), ip(1), &pairs()).unwrap();
        s.cancel(&j.id);
        c.advance(Duration::from_secs(60));
    }
    assert_eq!(
        err_of(s.create(req(), ip(1), &pairs())),
        (ErrorStatus::TooManyRequests, "hourly_limit", Some(3300))
    );
}

#[test]
fn cancel_reports_running_atomically() {
    let (s, _c, _d) = setup();
    assert_eq!(s.cancel(&JobId::random()), CancelOutcome::NotFound);
    let waiting = s.create(req(), ip(1), &pairs()).unwrap();
    assert_eq!(s.cancel(&waiting.id), CancelOutcome::Other);
    let queued = s.create(req(), ip(2), &pairs()).unwrap();
    s.uploads().mark_uploaded(&queued.id);
    let running = s.create(req(), ip(3), &pairs()).unwrap();
    s.uploads().mark_uploaded(&running.id);
    let taken = s.registry().take_next().unwrap();
    assert_eq!(taken.id, queued.id);
    assert_eq!(s.cancel(&queued.id), CancelOutcome::WasRunning);
    assert_eq!(s.get(&queued.id).unwrap().state, JobState::Cancelled);
    assert_eq!(s.cancel(&running.id), CancelOutcome::Other);
    assert!(s.registry().take_next().is_none());
    assert_eq!(s.cancel(&queued.id), CancelOutcome::Other);
}

#[test]
fn ok_after_cancel_is_ignored_by_finish_so_worker_must_remove() {
    let (s, _c, _d) = setup();
    let j = s.create(req(), ip(1), &pairs()).unwrap();
    s.uploads().mark_uploaded(&j.id);
    let taken = s.registry().take_next().unwrap();
    assert_eq!(s.cancel(&j.id), CancelOutcome::WasRunning);
    assert!(!s.registry().finish(&j.id, Ok(vec![])));
    let after = s.get(&j.id).unwrap();
    assert_eq!(after.state, JobState::Cancelled);
    assert!(taken.cancel.is_cancelled());
}

#[test]
fn deleting_a_job_does_not_reset_hourly_limit() {
    let (s, _c, _d) = setup();
    for _ in 0..5 {
        let j = s.create(req(), ip(1), &pairs()).unwrap();
        s.remove(&j.id);
    }
    assert_eq!(err_of(s.create(req(), ip(1), &pairs())).1, "hourly_limit");
}

#[test]
fn second_active_job_same_ip_is_429() {
    let (s, _c, _d) = setup();
    let j = s.create(req(), ip(1), &pairs()).unwrap();
    s.uploads().mark_uploaded(&j.id);
    assert_eq!(
        err_of(s.create(req(), ip(1), &pairs())),
        (ErrorStatus::TooManyRequests, "active_job", None)
    );
    let t = s.registry().take_next().unwrap();
    assert_eq!(t.id, j.id);
    assert_eq!(err_of(s.create(req(), ip(1), &pairs())).1, "active_job");
    s.registry().finish(&j.id, Ok(vec![]));
    assert!(s.create(req(), ip(1), &pairs()).is_ok());
}

#[test]
fn third_waiting_upload_is_429() {
    let (s, _c, _d) = setup();
    s.create(req(), ip(1), &pairs()).unwrap();
    s.create(req(), ip(1), &pairs()).unwrap();
    assert_eq!(
        err_of(s.create(req(), ip(1), &pairs())),
        (ErrorStatus::TooManyRequests, "uploads_in_progress", None)
    );
}

#[test]
fn queue_full_is_503() {
    let (s, _c, _d) = setup();
    for n in 0..20 {
        let j = s.create(req(), ip(n + 1), &pairs()).unwrap();
        s.uploads().mark_uploaded(&j.id);
    }
    assert_eq!(
        err_of(s.create(req(), ip(100), &pairs())),
        (ErrorStatus::ServiceUnavailable, "queue_full", Some(60))
    );
    s.registry().take_next().unwrap();
    assert!(s.create(req(), ip(100), &pairs()).is_ok());
}

#[test]
fn other_ip_not_limited() {
    let (s, _c, _d) = setup();
    let j = s.create(req(), ip(1), &pairs()).unwrap();
    s.uploads().mark_uploaded(&j.id);
    assert!(s.create(req(), ip(2), &pairs()).is_ok());
}

#[test]
fn check_order_size_before_kind_before_pair() {
    let (s, _c, _d) = setup();
    let mut r = req();
    r.size = GIB + 1;
    r.kind = FileKind::Rfa;
    r.target = 2023;
    assert_eq!(err_of(s.create(r, ip(1), &pairs())).1, "too_large");
    let mut r = req();
    r.kind = FileKind::Rfa;
    r.target = 2023;
    assert_eq!(err_of(s.create(r, ip(1), &pairs())).1, "bad_kind");
}

#[test]
fn position_counts_queued_before_and_running() {
    let (s, _c, _d) = setup();
    let a = s.create(req(), ip(1), &pairs()).unwrap();
    let b = s.create(req(), ip(2), &pairs()).unwrap();
    let c3 = s.create(req(), ip(3), &pairs()).unwrap();
    s.uploads().mark_uploaded(&a.id);
    s.uploads().mark_uploaded(&b.id);
    s.uploads().mark_uploaded(&c3.id);
    assert_eq!(s.registry().position(&a.id), Some(0));
    assert_eq!(s.registry().position(&b.id), Some(1));
    assert_eq!(s.registry().position(&c3.id), Some(2));
    assert_eq!(s.registry().take_next().unwrap().id, a.id);
    assert_eq!(s.registry().position(&b.id), Some(1));
    assert_eq!(s.registry().position(&c3.id), Some(2));
    assert_eq!(s.registry().position(&JobId::random()), None);
}

#[test]
fn limits_reset_after_hour() {
    let (s, c, _d) = setup();
    for _ in 0..5 {
        let j = s.create(req(), ip(1), &pairs()).unwrap();
        s.cancel(&j.id);
    }
    assert_eq!(
        err_of(s.create(req(), ip(1), &pairs())),
        (ErrorStatus::TooManyRequests, "hourly_limit", Some(3600))
    );
    c.advance(Duration::from_secs(3600));
    assert!(s.create(req(), ip(1), &pairs()).is_ok());
}

#[test]
fn finish_sets_expiry_and_state() {
    let (s, c, _d) = setup();
    let a = s.create(req(), ip(1), &pairs()).unwrap();
    s.uploads().mark_uploaded(&a.id);
    let t0 = c.now();
    s.registry().take_next().unwrap();
    assert_eq!(s.get(&a.id).unwrap().started_at, Some(t0));
    c.advance(Duration::from_secs(10));
    let d = DroppedElement {
        element_id: 1,
        class: "Wall".into(),
        reason: crate::model::DropReason::NoRule,
        cascade_from: None,
    };
    assert!(s.registry().finish(&a.id, Ok(vec![d.clone()])));
    let j = s.get(&a.id).unwrap();
    assert_eq!(j.state, JobState::Done);
    assert_eq!(j.dropped, vec![d]);
    assert_eq!(j.finished_at, Some(c.now()));
    assert_eq!(j.expires_at, Some(c.now() + chrono::Duration::hours(2)));

    let b = s.create(req(), ip(1), &pairs()).unwrap();
    s.uploads().mark_uploaded(&b.id);
    s.registry().take_next().unwrap();
    assert!(
        s.registry()
            .finish(&b.id, Err((ErrorKind::Corrupt, "bad".into())))
    );
    assert!(!s.registry().finish(&b.id, Ok(vec![])));
    let j = s.get(&b.id).unwrap();
    assert_eq!(j.state, JobState::Failed);
    assert_eq!(j.error.as_ref().unwrap().kind, ErrorKind::Corrupt);
    assert_eq!(j.expires_at, Some(c.now() + chrono::Duration::minutes(15)));
}

#[test]
fn cancel_cancels_token_and_is_not_overridden_by_finish() {
    let (s, _c, _d) = setup();
    let a = s.create(req(), ip(1), &pairs()).unwrap();
    s.uploads().mark_uploaded(&a.id);
    let running = s.registry().take_next().unwrap();
    s.cancel(&a.id);
    assert!(running.cancel.is_cancelled());
    assert_eq!(s.get(&a.id).unwrap().state, JobState::Cancelled);
    s.registry().finish(&a.id, Ok(vec![]));
    assert_eq!(s.get(&a.id).unwrap().state, JobState::Cancelled);
}

#[test]
fn upload_tracking_records_received_and_failure() {
    let (s, c, _d) = setup();
    let a = s.create(req(), ip(1), &pairs()).unwrap();
    assert_eq!(s.uploads().add_received(&a.id, 10), 10);
    assert_eq!(s.uploads().add_received(&a.id, 5), 15);
    s.uploads()
        .set_failed_upload(&a.id, ErrorKind::Failed, "upload broke".into());
    let j = s.get(&a.id).unwrap();
    assert_eq!(j.state, JobState::Failed);
    assert_eq!(j.expires_at, Some(c.now() + chrono::Duration::minutes(15)));
}

#[tokio::test]
async fn next_job_waits_for_upload() {
    let (s, _c, _d) = setup();
    let s = Arc::new(s);
    let a = s.create(req(), ip(1), &pairs()).unwrap();
    let s2 = s.clone();
    let h = tokio::spawn(async move { s2.registry().next_job().await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!h.is_finished());
    s.uploads().mark_uploaded(&a.id);
    let got = tokio::time::timeout(Duration::from_secs(2), h)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.id, a.id);
    assert_eq!(got.state, JobState::Running);
}

#[tokio::test]
async fn next_job_sees_job_queued_before_wait() {
    let (s, _c, _d) = setup();
    let a = s.create(req(), ip(1), &pairs()).unwrap();
    s.uploads().mark_uploaded(&a.id);
    let got = tokio::time::timeout(Duration::from_secs(2), s.registry().next_job())
        .await
        .unwrap();
    assert_eq!(got.id, a.id);
}

fn done_job(s: &JobStore) -> Job {
    let a = s.create(req(), ip(1), &pairs()).unwrap();
    std::fs::write(s.paths().input_path(&a), b"x").unwrap();
    s.uploads().mark_uploaded(&a.id);
    s.registry().take_next().unwrap();
    s.registry().finish(&a.id, Ok(Vec::new()));
    s.get(&a.id).unwrap()
}

#[test]
fn expire_deletes_files_and_keeps_record_for_a_day() {
    let (s, c, _d) = setup();
    let a = done_job(&s);
    let now = c.now();
    assert!(s.lifecycle().expire(&a.id, now));
    let after = s.get(&a.id).unwrap();
    assert_eq!(after.state, JobState::Expired);
    assert_eq!(after.expires_at, Some(now + chrono::Duration::hours(24)));
    assert!(!s.paths().job_dir(&a).exists());
    assert!(
        !s.lifecycle().expire(&a.id, now),
        "only done or failed jobs expire"
    );
}

#[test]
fn expire_ignores_queued_and_unknown_jobs() {
    let (s, c, _d) = setup();
    let a = s.create(req(), ip(1), &pairs()).unwrap();
    s.uploads().mark_uploaded(&a.id);
    assert!(!s.lifecycle().expire(&a.id, c.now()));
    assert_eq!(s.get(&a.id).unwrap().state, JobState::Queued);
    assert!(s.paths().job_dir(&a).exists());
    assert!(!s.lifecycle().expire(&JobId::random(), c.now()));
}

#[test]
fn a_failed_job_counts_its_input_unless_its_report_took_it() {
    let (s, _c, _d) = setup();
    let a = s.create(req(), ip(1), &pairs()).unwrap();
    s.uploads().add_received(&a.id, 1000);
    s.uploads().mark_uploaded(&a.id);
    s.registry().take_next().unwrap();
    s.registry()
        .finish(&a.id, Err((ErrorKind::Failed, "x".into())));
    let job = |s: &JobStore| s.get(&a.id).unwrap();
    assert_eq!(disk_use(&job(&s)), 1000);
    s.reports().set_report_code(&a.id, "R-AAAAAA".into());
    s.reports().set_already_reported(&a.id);
    assert_eq!(disk_use(&job(&s)), 1000);
    s.reports().set_report_owned(&a.id);
    assert_eq!(disk_use(&job(&s)), 0);
}

#[test]
fn set_report_code_only_once() {
    let (s, _c, _d) = setup();
    let a = done_job(&s);
    assert!(s.reports().set_report_code(&a.id, "R-AAAAAA".into()));
    assert!(!s.reports().set_report_code(&a.id, "R-BBBBBB".into()));
    assert_eq!(
        s.get(&a.id).unwrap().report_code.as_deref(),
        Some("R-AAAAAA")
    );
    assert!(
        !s.reports()
            .set_report_code(&JobId::random(), "R-CCCCCC".into())
    );
}

#[test]
fn snapshot_lists_every_job() {
    let (s, _c, _d) = setup();
    let a = s.create(req(), ip(1), &pairs()).unwrap();
    let b = s.create(req(), ip(2), &pairs()).unwrap();
    let mut ids: Vec<_> = s
        .lifecycle()
        .snapshot()
        .iter()
        .map(|j| j.id.to_string())
        .collect();
    ids.sort();
    let mut want = vec![a.id.to_string(), b.id.to_string()];
    want.sort();
    assert_eq!(ids, want);
}

#[test]
fn waiting_removal_rechecks_state_under_the_lock() {
    let (s, c, _d) = setup();
    let a = s.create(req(), ip(1), &pairs()).unwrap();
    let later = c.now() + chrono::Duration::hours(2);
    let stale = s.lifecycle().snapshot();
    assert_eq!(stale[0].state, JobState::WaitingUpload);
    s.uploads().mark_uploaded(&a.id);
    assert!(!s.lifecycle().remove_stale_upload(&a.id, later));
    assert_eq!(s.get(&a.id).unwrap().state, JobState::Queued);
    assert!(s.paths().job_dir(&a).exists());
    let b = s.create(req(), ip(2), &pairs()).unwrap();
    assert!(!s.lifecycle().remove_stale_upload(&b.id, c.now()));
    assert!(s.lifecycle().remove_stale_upload(&b.id, later));
    assert!(s.get(&b.id).is_none());
    assert!(!s.paths().job_dir(&b).exists());
}

#[test]
fn upload_with_recent_data_is_kept_until_the_6_hour_cap() {
    let (s, c, _d) = setup();
    let a = s.create(req(), ip(1), &pairs()).unwrap();
    for _ in 0..7 {
        c.advance(Duration::from_secs(50 * 60));
        assert!(!s.lifecycle().remove_stale_upload(&a.id, c.now()), "still active");
        s.uploads().add_received(&a.id, 1);
    }
    assert_eq!(s.get(&a.id).unwrap().last_activity, c.now());
    c.advance(Duration::from_secs(10 * 60));
    assert!(
        !s.lifecycle().remove_stale_upload(&a.id, c.now()),
        "exactly 6 h is not over"
    );
    c.advance(Duration::from_secs(1));
    assert!(s.lifecycle().remove_stale_upload(&a.id, c.now()));
}

#[test]
fn idle_hour_after_last_chunk_removes_upload() {
    let (s, c, _d) = setup();
    let a = s.create(req(), ip(1), &pairs()).unwrap();
    c.advance(Duration::from_secs(1800));
    s.uploads().add_received(&a.id, 1);
    c.advance(Duration::from_secs(3600));
    assert!(!s.lifecycle().remove_stale_upload(&a.id, c.now()), "exactly 1 h idle");
    c.advance(Duration::from_secs(1));
    assert!(s.lifecycle().remove_stale_upload(&a.id, c.now()));
}

fn sized(size: u64) -> NewJob {
    NewJob { size, ..req() }
}

#[test]
fn disk_budget_counts_reservations_outputs_and_kept_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(
        chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap(),
    ));
    let s = JobStore::new(dir.path().to_path_buf(), clock).with_disk_budget(1000);
    let a = s.create(sized(200), ip(1), &pairs()).unwrap();
    let b = s.create(sized(250), ip(2), &pairs()).unwrap();
    let full = s.create(sized(60), ip(3), &pairs()).unwrap_err();
    assert_eq!(
        (full.status, full.code, full.retry_after_s),
        (ErrorStatus::ServiceUnavailable, "server_full", Some(600))
    );
    assert!(
        s.create(sized(50), ip(3), &pairs()).is_ok(),
        "exactly the budget fits"
    );
    s.uploads().mark_uploaded(&a.id);
    s.registry().take_next().unwrap();
    s.registry().finish_done(&a.id, Vec::new(), 30);
    assert!(s.create(sized(170), ip(4), &pairs()).is_ok());
    s.uploads().add_received(&b.id, 250);
    s.uploads()
        .set_failed_upload(&b.id, ErrorKind::DiskFull, "x".into());
    assert_eq!(
        s.create(sized(141), ip(5), &pairs()).unwrap_err().code,
        "server_full"
    );
    assert!(s.create(sized(140), ip(5), &pairs()).is_ok());
}

#[test]
fn ipv6_clients_count_by_slash_64() {
    let (s, _c, _d) = setup();
    let v6 = |last: u16| IpAddr::from([0x2001, 0xdb8, 1, 2, 0, 0, 0, last]);
    s.create(req(), v6(1), &pairs()).unwrap();
    s.create(req(), v6(2), &pairs()).unwrap();
    assert_eq!(
        err_of(s.create(req(), v6(3), &pairs())).1,
        "uploads_in_progress"
    );
    let other_net = IpAddr::from([0x2001, 0xdb8, 1, 3, 0, 0, 0, 1]);
    assert!(s.create(req(), other_net, &pairs()).is_ok());
    assert_eq!(rate_key("::ffff:10.0.0.1".parse().unwrap()), ip(1));
    assert_eq!(rate_key(ip(7)), ip(7));
}

#[test]
fn refused_requests_leave_no_history_and_old_history_is_pruned() {
    let (s, c, _d) = setup();
    let mut bad = req();
    bad.target = 2023;
    assert!(s.create(bad, ip(1), &pairs()).is_err());
    let j = s.create(req(), ip(2), &pairs()).unwrap();
    s.create(req(), ip(2), &pairs()).unwrap();
    assert!(s.create(req(), ip(2), &pairs()).is_err());
    assert_eq!(s.lifecycle().history_len(), 1);
    s.remove(&j.id);
    c.advance(Duration::from_secs(3599));
    s.lifecycle().prune_history(c.now());
    assert_eq!(s.lifecycle().history_len(), 1);
    c.advance(Duration::from_secs(1));
    s.lifecycle().prune_history(c.now());
    assert_eq!(s.lifecycle().history_len(), 0);
}

#[test]
fn expiry_clears_the_file_name() {
    let (s, c, _d) = setup();
    let a = done_job(&s);
    assert!(s.lifecycle().expire(&a.id, c.now()));
    assert_eq!(s.get(&a.id).unwrap().name, "");
}

#[test]
fn cancel_all_cancels_unfinished_jobs() {
    let (s, _c, _d) = setup();
    let waiting = s.create(req(), ip(1), &pairs()).unwrap();
    let running = s.create(req(), ip(2), &pairs()).unwrap();
    s.uploads().mark_uploaded(&running.id);
    let taken = s.registry().take_next().unwrap();
    let done = done_job(&s);
    s.lifecycle().cancel_all();
    assert_eq!(s.get(&waiting.id).unwrap().state, JobState::Cancelled);
    assert!(taken.cancel.is_cancelled());
    assert!(s.lifecycle().has_cancelled_running());
    assert_eq!(s.get(&done.id).unwrap().state, JobState::Done);
    s.remove(&running.id);
    assert!(!s.lifecycle().has_cancelled_running());
}

#[test]
fn only_unstarted_cancelled_jobs_are_removed() {
    let (s, _c, _d) = setup();
    let a = s.create(req(), ip(1), &pairs()).unwrap();
    s.cancel(&a.id);
    assert!(s.lifecycle().remove_unstarted_cancelled(&a.id));
    assert!(s.get(&a.id).is_none());

    let b = s.create(req(), ip(2), &pairs()).unwrap();
    s.uploads().mark_uploaded(&b.id);
    s.registry().take_next().unwrap();
    s.cancel(&b.id);
    assert_eq!(s.get(&b.id).unwrap().state, JobState::Cancelled);
    assert!(!s.lifecycle().remove_unstarted_cancelled(&b.id));
    assert!(s.paths().job_dir(&b).exists());
}

fn assert_claim_failed(s: &JobStore, id: &JobId, expected_claimed: bool) {
    let claim = s.reports().claim_report(id, ReportKind::Failed);
    if expected_claimed {
        assert!(matches!(claim, ReportClaim::Claimed(_)));
    } else {
        assert!(matches!(claim, ReportClaim::AlreadyReported));
    }
}

#[test]
fn claim_report_is_exclusive() {
    let (s, c, _d) = setup();
    let a = s.create(req(), ip(1), &pairs()).unwrap();
    assert!(matches!(
        s.reports().claim_report(&a.id, ReportKind::Failed),
        ReportClaim::NotFailed
    ));
    assert!(matches!(
        s.reports().claim_report(&JobId::random(), ReportKind::Failed),
        ReportClaim::NotFound
    ));
    s.uploads().mark_uploaded(&a.id);
    s.registry().take_next().unwrap();
    s.registry()
        .finish(&a.id, Err((ErrorKind::Failed, "x".into())));
    assert_claim_failed(&s, &a.id, true);
    assert_claim_failed(&s, &a.id, false);
    s.reports().release_report(&a.id);
    assert_claim_failed(&s, &a.id, true);
    assert!(s.reports().set_report_code(&a.id, "R-AAAAAA".into()));
    assert_claim_failed(&s, &a.id, false);
    s.lifecycle().expire(&a.id, c.now());
    assert!(matches!(
        s.reports().claim_report(&a.id, ReportKind::Failed),
        ReportClaim::Expired
    ));
}

#[test]
fn orphan_dir_detection() {
    let (s, _c, _d) = setup();
    let live = s.create(req(), ip(1), &pairs()).unwrap();
    assert!(!s.lifecycle().is_orphan_dir(&live.id.to_string()));
    assert!(s.lifecycle().is_orphan_dir("not-an-id"));
    assert!(s.lifecycle().is_orphan_dir(&JobId::random().to_string()));
    let done = done_job(&s);
    s.lifecycle().expire(&done.id, _c.now());
    assert!(s.lifecycle().is_orphan_dir(&done.id.to_string()));
}

fn done_for(s: &JobStore, req: NewJob, ip: IpAddr) -> Job {
    let a = s.create(req, ip, &pairs()).unwrap();
    s.uploads().mark_uploaded(&a.id);
    s.registry().take_next().unwrap();
    s.registry().finish_done(&a.id, Vec::new(), 30);
    s.get(&a.id).unwrap()
}

fn start_err(r: Result<OpenReportStart, DomainError>) -> (ErrorStatus, &'static str, Option<u64>) {
    let e = r.expect_err("expected an error");
    (e.status, e.code, e.retry_after_s)
}

#[test]
fn done_job_is_kept_for_2_hours() {
    let (s, c, _d) = setup();
    let a = done_job(&s);
    assert_eq!(a.expires_at, Some(c.now() + chrono::Duration::minutes(120)));
}

#[test]
fn open_report_start_maps_job_states() {
    let (s, c, _d) = setup();
    let size = req().size;
    let start = |id: &JobId| s.uploads().open_report_start(id, size, None, ip(9));
    assert_eq!(
        start_err(start(&JobId::random())),
        (ErrorStatus::NotFound, "not_found", None)
    );
    let waiting = s.create(req(), ip(1), &pairs()).unwrap();
    assert_eq!(
        start_err(start(&waiting.id)),
        (ErrorStatus::Conflict, "not_done", None)
    );
    let queued = s.create(req(), ip(2), &pairs()).unwrap();
    s.uploads().mark_uploaded(&queued.id);
    assert_eq!(start_err(start(&queued.id)).1, "not_done");
    s.registry().take_next().unwrap();
    assert_eq!(start_err(start(&queued.id)).1, "not_done", "running");
    s.registry()
        .finish(&queued.id, Err((ErrorKind::Failed, "x".into())));
    assert_eq!(start_err(start(&queued.id)).1, "not_done", "failed");
    s.cancel(&waiting.id);
    assert_eq!(start_err(start(&waiting.id)).1, "not_done", "cancelled");

    let done = done_for(&s, req(), ip(3));
    assert_eq!(start(&done.id).unwrap(), OpenReportStart::Opened);
    let open = s.get(&done.id).unwrap().open_report.unwrap();
    assert_eq!((open.received, open.note), (0, None));
    s.lifecycle().expire(&done.id, c.now());
    assert_eq!(
        start_err(start(&done.id)),
        (ErrorStatus::Gone, "expired", None)
    );
}

#[test]
fn open_report_start_checks_size_and_earlier_reports() {
    let (s, _c, _d) = setup();
    let a = done_for(&s, req(), ip(1));
    assert_eq!(
        start_err(s.uploads().open_report_start(&a.id, 999, None, ip(1))),
        (ErrorStatus::Conflict, "size_mismatch", None)
    );
    assert!(s.get(&a.id).unwrap().open_report.is_none());

    let b = done_for(&s, req(), ip(2));
    assert!(matches!(
        s.reports().claim_report(&b.id, ReportKind::DoesNotOpen),
        ReportClaim::Claimed(_)
    ));
    assert_eq!(
        start_err(s.uploads().open_report_start(&b.id, 1000, None, ip(2))),
        (ErrorStatus::Conflict, "already_reported", None)
    );
    assert!(s.reports().set_report_code(&b.id, "R-AAAAAA".into()));
    assert_eq!(
        start_err(s.uploads().open_report_start(&b.id, 1000, None, ip(2))).1,
        "already_reported"
    );
}

#[test]
fn open_report_start_again_resumes_and_updates_the_note() {
    let (s, c, _d) = setup();
    let a = done_for(&s, req(), ip(1));
    let first = s
        .uploads()
        .open_report_start(&a.id, 1000, Some("first".into()), ip(1));
    assert_eq!(first.unwrap(), OpenReportStart::Opened);
    c.advance(Duration::from_secs(60));
    assert_eq!(s.uploads().open_report_add_received(&a.id, 400), 400);
    let active = c.now();
    c.advance(Duration::from_secs(60));
    let again = s
        .uploads()
        .open_report_start(&a.id, 1000, Some("second".into()), ip(1));
    assert_eq!(again.unwrap(), OpenReportStart::Resumed);
    let open = s.get(&a.id).unwrap().open_report.unwrap();
    assert_eq!(open.received, 400, "the offset is kept");
    assert_eq!(open.note.as_deref(), Some("second"));
    assert_eq!(open.last_activity, active, "asking again is not activity");
}

#[test]
fn resuming_without_data_does_not_keep_an_idle_report_open() {
    let (s, c, _d) = setup();
    let a = done_for(&s, req(), ip(1));
    s.uploads()
        .open_report_start(&a.id, 1000, None, ip(1))
        .unwrap();
    c.advance(Duration::from_secs(59 * 60));
    s.uploads()
        .open_report_start(&a.id, 1000, None, ip(1))
        .unwrap();
    c.advance(Duration::from_secs(2 * 60));
    assert!(s.uploads().close_idle_open_report(&a.id, c.now()));
}

#[test]
fn open_reports_count_as_uploads_in_progress() {
    let (s, _c, _d) = setup();
    let a = done_for(&s, req(), ip(1));
    let b = done_for(&s, req(), ip(1));
    let c = done_for(&s, req(), ip(3));
    let d = done_for(&s, req(), ip(3));
    s.create(req(), ip(1), &pairs()).unwrap();
    assert!(s.uploads().open_report_start(&a.id, 1000, None, ip(1)).is_ok());
    assert_eq!(
        start_err(s.uploads().open_report_start(&b.id, 1000, None, ip(1))),
        (ErrorStatus::TooManyRequests, "uploads_in_progress", None)
    );
    assert_eq!(
        err_of(s.create(req(), ip(1), &pairs())),
        (ErrorStatus::TooManyRequests, "uploads_in_progress", None)
    );
    assert_eq!(
        s.uploads().open_report_start(&a.id, 1000, None, ip(1)).unwrap(),
        OpenReportStart::Resumed
    );
    assert!(s.uploads().open_report_start(&b.id, 1000, None, ip(2)).is_ok());
    assert!(s.uploads().open_report_start(&c.id, 1000, None, ip(2)).is_ok());
    assert_eq!(
        start_err(s.uploads().open_report_start(&d.id, 1000, None, ip(2))).1,
        "uploads_in_progress"
    );
}

#[test]
fn open_report_reserves_disk_for_the_original() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(
        chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap(),
    ));
    let s = JobStore::new(dir.path().to_path_buf(), clock).with_disk_budget(450);
    let a = done_for(&s, sized(200), ip(1));
    let b = done_for(&s, sized(200), ip(2));
    assert!(s.uploads().open_report_start(&a.id, 200, None, ip(1)).is_ok());
    assert_eq!(
        err_of(s.create(sized(100), ip(3), &pairs())),
        (ErrorStatus::ServiceUnavailable, "server_full", Some(600))
    );
    assert_eq!(
        start_err(s.uploads().open_report_start(&b.id, 200, None, ip(2))),
        (ErrorStatus::ServiceUnavailable, "server_full", Some(600))
    );
    s.uploads().open_report_close(&a.id);
    assert!(s.uploads().open_report_start(&b.id, 200, None, ip(2)).is_ok());
}

#[test]
fn open_report_upload_limit_is_checked_before_the_disk_budget() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(
        chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap(),
    ));
    let s = JobStore::new(dir.path().to_path_buf(), clock).with_disk_budget(400);
    let a = done_for(&s, sized(200), ip(1));
    s.create(sized(100), ip(1), &pairs()).unwrap();
    s.create(sized(10), ip(1), &pairs()).unwrap();
    assert_eq!(
        start_err(s.uploads().open_report_start(&a.id, 200, None, ip(1))).1,
        "uploads_in_progress"
    );
}

#[test]
fn open_report_does_not_count_toward_the_hourly_limit() {
    let (s, _c, _d) = setup();
    let first = done_for(&s, req(), ip(1));
    for _ in 0..3 {
        done_for(&s, req(), ip(1));
    }
    assert!(
        s.uploads()
            .open_report_start(&first.id, 1000, None, ip(1))
            .is_ok()
    );
    s.create(req(), ip(1), &pairs()).unwrap();
    assert_eq!(err_of(s.create(req(), ip(1), &pairs())).1, "hourly_limit");
}

#[test]
fn claim_report_follows_the_report_kind() {
    let (s, _c, _d) = setup();
    let done = done_for(&s, req(), ip(1));
    assert!(matches!(
        s.reports().claim_report(&done.id, ReportKind::Failed),
        ReportClaim::NotFailed
    ));
    let failed = s.create(req(), ip(2), &pairs()).unwrap();
    s.uploads().mark_uploaded(&failed.id);
    s.registry().take_next().unwrap();
    s.registry()
        .finish(&failed.id, Err((ErrorKind::Failed, "x".into())));
    assert!(matches!(
        s.reports().claim_report(&failed.id, ReportKind::DoesNotOpen),
        ReportClaim::NotDone
    ));
    assert!(matches!(
        s.reports().claim_report(&done.id, ReportKind::DoesNotOpen),
        ReportClaim::Claimed(_)
    ));
    assert!(matches!(
        s.reports().claim_report(&failed.id, ReportKind::Failed),
        ReportClaim::Claimed(_)
    ));
}

#[test]
fn concurrent_open_report_claims_give_one_winner() {
    let (s, _c, _d) = setup();
    let s = Arc::new(s);
    let done = done_for(&s, req(), ip(1));
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let s = s.clone();
            std::thread::spawn(move || {
                matches!(
                    s.reports().claim_report(&done.id, ReportKind::DoesNotOpen),
                    ReportClaim::Claimed(_)
                )
            })
        })
        .collect();
    let won = threads
        .into_iter()
        .map(|t| t.join().unwrap())
        .filter(|w| *w)
        .count();
    assert_eq!(won, 1);
}

#[test]
fn report_input_path_is_in_the_job_dir() {
    let (s, _c, _d) = setup();
    let a = done_job(&s);
    assert!(
        s.paths()
            .report_input_path(&a)
            .ends_with(format!("{}/report-input.rvt", a.id))
    );
}

#[test]
fn idle_open_report_is_closed_and_its_file_removed() {
    let (s, c, _d) = setup();
    let a = done_for(&s, req(), ip(1));
    s.uploads()
        .open_report_start(&a.id, 1000, None, ip(1))
        .unwrap();
    c.advance(Duration::from_secs(600));
    s.uploads().open_report_add_received(&a.id, 10);
    let path = s.paths().report_input_path(&a);
    std::fs::write(&path, b"0123456789").unwrap();
    c.advance(Duration::from_secs(3600));
    assert!(
        !s.uploads().close_idle_open_report(&a.id, c.now()),
        "exactly 1 h idle"
    );
    c.advance(Duration::from_secs(1));
    assert!(s.uploads().close_idle_open_report(&a.id, c.now()));
    let after = s.get(&a.id).unwrap();
    assert!(after.open_report.is_none());
    assert_eq!(after.state, JobState::Done);
    assert!(!path.exists());
    assert!(s.paths().job_dir(&a).is_dir(), "the job keeps its converted file");
}

#[test]
fn open_report_being_finished_is_not_closed_as_idle() {
    let (s, c, _d) = setup();
    let a = done_for(&s, req(), ip(1));
    s.uploads()
        .open_report_start(&a.id, 1000, None, ip(1))
        .unwrap();
    assert!(matches!(
        s.reports().claim_report(&a.id, ReportKind::DoesNotOpen),
        ReportClaim::Claimed(_)
    ));
    c.advance(Duration::from_secs(2 * 3600));
    assert!(!s.uploads().close_idle_open_report(&a.id, c.now()));
    assert!(s.get(&a.id).unwrap().open_report.is_some());
}

#[test]
fn report_code_closes_the_open_report() {
    let (s, _c, _d) = setup();
    let a = done_for(&s, req(), ip(1));
    s.uploads()
        .open_report_start(&a.id, 1000, None, ip(1))
        .unwrap();
    assert!(s.reports().set_report_code(&a.id, "R-AAAAAA".into()));
    assert!(s.get(&a.id).unwrap().open_report.is_none());
}

fn needs_check_job(s: &JobStore, ip_last: u8) -> Job {
    let j = s.create(req(), ip(ip_last), &pairs()).unwrap();
    s.uploads().mark_uploaded(&j.id);
    let taken = s.registry().take_next().unwrap();
    assert_eq!(taken.id, j.id);
    assert!(s.registry().finish_needs_check(&j.id, true));
    s.get(&j.id).unwrap()
}

#[test]
fn needs_check_keeps_the_input_for_an_hour_then_expires() {
    let (s, c, _d) = setup();
    let j = needs_check_job(&s, 1);
    assert_eq!(j.state, JobState::NeedsCheck);
    assert!(j.incomplete);
    assert_eq!(
        j.expires_at.unwrap() - j.finished_at.unwrap(),
        chrono::Duration::minutes(60)
    );
    assert_eq!(disk_use(&j), j.size);
    assert!(!s.registry().finish(&j.id, Ok(Vec::new())));
    assert!(!s.registry().finish_needs_check(&j.id, false));
    c.advance(std::time::Duration::from_secs(61 * 60));
    assert!(s.lifecycle().expire(&j.id, c.now()));
    assert_eq!(s.get(&j.id).unwrap().state, JobState::Expired);
    assert!(!s.paths().job_dir(&j).exists());
    assert_eq!(s.registry().confirm(&j.id).unwrap_err().code, "expired");
}

#[test]
fn confirm_queues_the_job_again_once() {
    let (s, _c, _d) = setup();
    let j = needs_check_job(&s, 1);
    let other = s.create(req(), ip(1), &pairs()).unwrap();
    s.uploads().mark_uploaded(&other.id);
    assert_eq!(s.registry().confirm(&j.id).unwrap_err().code, "active_job");
    s.cancel(&other.id);
    s.registry().confirm(&j.id).unwrap();
    let q = s.get(&j.id).unwrap();
    assert_eq!(q.state, JobState::Queued);
    assert!(q.confirmed_opens_in_revit);
    assert!(!q.incomplete);
    assert_eq!(
        (q.started_at, q.finished_at, q.expires_at),
        (None, None, None)
    );
    assert_eq!(
        s.registry().confirm(&j.id).unwrap_err().code,
        "not_needs_check"
    );
    assert_eq!(
        s.registry().confirm(&JobId::random()).unwrap_err().code,
        "not_found"
    );
    let taken = s.registry().take_next().unwrap();
    assert_eq!(taken.id, j.id);
    assert!(taken.confirmed_opens_in_revit);
}

#[test]
fn confirm_needs_room_for_the_output() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(
        chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap(),
    ));
    let s = JobStore::new(dir.path().to_path_buf(), clock).with_disk_budget(3100);
    let j = needs_check_job(&s, 1);
    let _other = s.create(req(), ip(2), &pairs()).unwrap();
    assert_eq!(s.registry().confirm(&j.id).unwrap_err().code, "server_full");
}

#[test]
fn a_finished_conversion_tunes_the_estimate() {
    let (s, c, _d) = setup();
    let mut r = req();
    r.size = 100 << 20;
    let before = s.estimate(r.size, 2);
    assert_eq!(before.as_secs(), 45);
    let j = s.create(r, ip(1), &pairs()).unwrap();
    s.uploads().mark_uploaded(&j.id);
    s.registry().take_next().unwrap();
    c.advance(Duration::from_secs(11));
    assert!(s.registry().finish_done(&j.id, Vec::new(), 1));
    assert!(s.estimate(100 << 20, 2) < before);
}
