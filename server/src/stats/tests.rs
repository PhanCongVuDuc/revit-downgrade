use super::model::State;
use super::persistence::person_id;
use super::*;
use chrono::{DateTime, TimeZone, Utc};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn day(d: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, d, 12, 0, 0).unwrap()
}

fn ip(s: &str) -> IpAddr {
    s.parse().unwrap()
}

fn open(dir: &Path) -> Stats {
    Stats::open(dir.join("stats"), day(29))
}

fn stats_file(dir: &Path) -> PathBuf {
    dir.join("stats").join("stats.json")
}

fn key_file(dir: &Path) -> PathBuf {
    dir.join("stats").join("key")
}

fn counts(s: &Stats) -> (u64, u64, u64, u64) {
    let snap = s.snapshot().expect("statistics available");
    let contributed = match &*s.lock() {
        State::Available(a) => a.totals.contributed,
        State::Unavailable => panic!("statistics unavailable"),
    };
    (snap.people, snap.succeeded, snap.failed, contributed)
}

fn tally(s: &Stats) -> (u64, u64, u64) {
    let snap = s.snapshot().expect("statistics available");
    assert!(snap.pending <= snap.failed, "{snap:?}");
    (snap.failed, snap.pending, snap.fixed)
}

const VALID: &str = r#"{"version":1,"since":"2026-10-01","succeeded":4,"failed":2,"contributed":1,"people":["00112233445566778899aabbccddeeff"]}"#;

fn seed(dir: &Path, json: &str) {
    std::fs::create_dir_all(dir.join("stats")).unwrap();
    std::fs::write(stats_file(dir), json).unwrap();
    std::fs::write(key_file(dir), "ab".repeat(32)).unwrap();
}

#[test]
fn first_open_starts_at_zero_today() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    assert_eq!(
        s.snapshot(),
        Some(Snapshot {
            since: "2026-10-29".into(),
            people: 0,
            succeeded: 0,
            failed: 0,
            pending: 0,
            fixed: 0,
        })
    );
    assert!(stats_file(dir.path()).is_file());
    assert!(key_file(dir.path()).is_file());
}

#[test]
fn totals_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    {
        let s = open(dir.path());
        s.record_success(ip("203.0.113.7"), None, 2024);
        s.record_success(ip("203.0.113.7"), None, 2024);
        s.record_failure_kept(ip("203.0.113.7"), None, 2024, "R-AAAAAA", &[]);
    }
    let s = Stats::open(dir.path().join("stats"), day(30));
    let snap = s.snapshot().unwrap();
    assert_eq!(snap.since, "2026-10-29");
    assert_eq!(counts(&s), (1, 2, 1, 1));
}

#[test]
fn people_counted_by_address_and_ipv6_network() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    s.record_success(ip("203.0.113.7"), None, 2024);
    s.record_failure(ip("203.0.113.7"), None, 2024);
    assert_eq!(counts(&s).0, 1);
    s.record_success(ip("2001:db8:1:2::5"), None, 2024);
    s.record_success(ip("2001:db8:1:2:aaaa::9"), None, 2024);
    assert_eq!(counts(&s).0, 2);
    s.record_success(ip("198.51.100.4"), None, 2024);
    assert_eq!(counts(&s), (3, 4, 1, 0));
}

#[test]
fn file_holds_no_address() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    s.record_success(ip("203.0.113.7"), None, 2024);
    s.record_failure(ip("2001:db8:1:2::5"), None, 2024);
    let text = std::fs::read_to_string(stats_file(dir.path())).unwrap();
    for needle in ["203.0.113.7", "2001:db8:1:2", "2001:db8"] {
        assert!(!text.contains(needle), "found {needle} in {text}");
    }
}

#[test]
fn bad_stats_file_is_unavailable_and_kept() {
    let upper = VALID.replace(
        "00112233445566778899aabbccddeeff",
        "00112233445566778899AABBCCDDEEFF",
    );
    let short = VALID.replace("00112233445566778899aabbccddeeff", "0011");
    let cases = [
        "{".to_string(),
        VALID.replace(r#""version":1"#, r#""version":2"#),
        VALID.replace(r#","contributed":1"#, ""),
        VALID.replace(r#""failed":2"#, r#""failed":"2""#),
        upper,
        short,
    ];
    for bad in cases {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path(), &bad);
        let s = open(dir.path());
        assert_eq!(s.snapshot(), None, "{bad}");
        s.record_success(ip("203.0.113.7"), None, 2024);
        s.record_failure_kept(ip("203.0.113.7"), None, 2024, "R-AAAAAA", &[]);
        assert_eq!(s.snapshot(), None);
        assert_eq!(
            std::fs::read(stats_file(dir.path())).unwrap(),
            bad.as_bytes()
        );
    }
}

#[test]
fn valid_seed_is_read() {
    let dir = tempfile::tempdir().unwrap();
    seed(dir.path(), VALID);
    let s = open(dir.path());
    assert_eq!(s.snapshot().unwrap().since, "2026-10-01");
    assert_eq!(counts(&s), (1, 4, 2, 1));
}

#[test]
fn bad_key_is_unavailable_and_kept() {
    for bad in [
        "nothex",
        &"AB".repeat(32),
        &"ab".repeat(31),
        &format!("{}\n\n", "ab".repeat(32)),
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("stats")).unwrap();
        std::fs::write(key_file(dir.path()), bad).unwrap();
        let s = open(dir.path());
        assert_eq!(s.snapshot(), None, "{bad:?}");
        s.record_success(ip("203.0.113.7"), None, 2024);
        assert_eq!(std::fs::read(key_file(dir.path())).unwrap(), bad.as_bytes());
        assert!(!stats_file(dir.path()).exists());
    }
}

#[test]
fn key_with_trailing_newline_is_accepted() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("stats")).unwrap();
    std::fs::write(key_file(dir.path()), format!("{}\n", "ab".repeat(32))).unwrap();
    assert!(open(dir.path()).snapshot().is_some());
}

#[test]
fn missing_key_is_regenerated_and_totals_kept() {
    let dir = tempfile::tempdir().unwrap();
    {
        let s = open(dir.path());
        s.record_success(ip("203.0.113.7"), None, 2024);
    }
    std::fs::remove_file(key_file(dir.path())).unwrap();
    let s = open(dir.path());
    assert_eq!(counts(&s), (1, 1, 0, 0));
    let key = std::fs::read_to_string(key_file(dir.path())).unwrap();
    assert_eq!(key.trim_end().len(), 64);
}

#[test]
fn leftover_temp_files_are_ignored_and_removed() {
    let dir = tempfile::tempdir().unwrap();
    seed(dir.path(), VALID);
    let tmp = dir.path().join("stats").join("stats.json.tmp");
    std::fs::write(&tmp, r#"{"version":1,"since":"2026-10-01","succeeded":99"#).unwrap();
    let s = open(dir.path());
    assert_eq!(counts(&s), (1, 4, 2, 1));
    assert!(!tmp.exists());
}

#[test]
fn failed_write_keeps_counts_for_the_next_write() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    let blocker = dir.path().join("stats").join("stats.json.tmp");
    std::fs::create_dir(&blocker).unwrap();
    s.record_success(ip("203.0.113.7"), None, 2024);
    s.record_failure_kept(ip("203.0.113.7"), None, 2024, "R-AAAAAA", &[]);
    assert_eq!(counts(&s), (1, 1, 1, 1));
    let on_disk = std::fs::read_to_string(stats_file(dir.path())).unwrap();
    assert!(on_disk.contains(r#""succeeded":0"#), "{on_disk}");

    std::fs::remove_dir(&blocker).unwrap();
    s.record_failure(ip("198.51.100.4"), None, 2024);
    drop(s);
    let s = open(dir.path());
    assert_eq!(counts(&s), (2, 1, 2, 1));
}

fn record_concurrent_outcome(s: &Stats, idx: usize, addr: &str) {
    if idx == 0 {
        s.record_failure(ip(addr), None, 2024);
    } else {
        s.record_success(ip(addr), None, 2024);
    }
}

#[test]
fn concurrent_outcomes_are_all_counted() {
    let dir = tempfile::tempdir().unwrap();
    let s = Arc::new(open(dir.path()));
    let threads: Vec<_> = ["203.0.113.1", "203.0.113.2", "203.0.113.3"]
        .into_iter()
        .enumerate()
        .map(|(i, addr)| {
            let s = s.clone();
            std::thread::spawn(move || record_concurrent_outcome(&s, i, addr))
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    assert_eq!(counts(&s), (3, 2, 1, 0));
    drop(s);
    assert_eq!(counts(&open(dir.path())), (3, 2, 1, 0));
}

#[test]
fn unopenable_moves_one_success_to_failed_and_contributed() {
    let dir = tempfile::tempdir().unwrap();
    {
        let s = open(dir.path());
        for _ in 0..3 {
            s.record_success(ip("203.0.113.7"), None, 2024);
        }
        s.record_failure(ip("203.0.113.7"), None, 2024);
        assert_eq!(counts(&s), (1, 3, 1, 0));
        s.record_unopenable(None, 2024, "R-AAAAAA");
        assert_eq!(counts(&s), (1, 2, 2, 1));
    }
    assert_eq!(counts(&open(dir.path())), (1, 2, 2, 1));
}

#[test]
fn unopenable_never_takes_succeeded_below_zero() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    s.record_unopenable(None, 2024, "R-AAAAAA");
    assert_eq!(counts(&s), (0, 0, 1, 1));
}

#[test]
fn unopenable_is_ignored_while_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    seed(dir.path(), "{");
    let s = open(dir.path());
    s.record_unopenable(None, 2024, "R-AAAAAA");
    assert_eq!(s.snapshot(), None);
    assert_eq!(std::fs::read(stats_file(dir.path())).unwrap(), b"{");
}

#[test]
fn snapshot_does_not_wait_for_a_write() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    s.record_success(ip("203.0.113.7"), None, 2024);
    let _writing = s.lock();
    assert_eq!(s.snapshot().map(|snap| snap.succeeded), Some(1));
}

const FILE: &str = "00112233445566778899aabbccddeeff";
const CLIENT: &str = "203.0.113.7";

fn open_on(dir: &Path, engine: &str) -> Stats {
    open(dir).with_engine_build(engine.into())
}

#[test]
fn a_failing_file_counts_once_however_often_it_is_sent() {
    let dir = tempfile::tempdir().unwrap();
    let s = open_on(dir.path(), "a");
    for _ in 0..3 {
        s.record_failure(ip(CLIENT), Some(FILE), 2024);
    }
    s.record_failure(ip("198.51.100.4"), Some(FILE), 2024);
    assert_eq!(counts(&s), (2, 0, 1, 0));
}

#[test]
fn different_files_count_separately_and_unknown_files_always_count() {
    let dir = tempfile::tempdir().unwrap();
    let s = open_on(dir.path(), "a");
    s.record_failure(ip(CLIENT), Some(FILE), 2024);
    s.record_failure(ip(CLIENT), Some("ffeeddccbbaa99887766554433221100"), 2024);
    s.record_failure(ip(CLIENT), None, 2024);
    s.record_failure(ip(CLIENT), None, 2024);
    assert_eq!(counts(&s).2, 4);
}

#[test]
fn a_file_that_converts_leaves_the_failures() {
    let dir = tempfile::tempdir().unwrap();
    open_on(dir.path(), "a").record_failure(ip(CLIENT), Some(FILE), 2024);
    let s = open_on(dir.path(), "b");
    s.record_success(ip(CLIENT), Some(FILE), 2024);
    assert_eq!(counts(&s), (1, 1, 0, 0));
    s.record_failure(ip(CLIENT), Some(FILE), 2024);
    assert_eq!(counts(&s).2, 1);
}

#[test]
fn a_shallower_success_proves_nothing_about_a_deeper_failure() {
    let dir = tempfile::tempdir().unwrap();
    let s = open_on(dir.path(), "a");
    s.record_failure(ip(CLIENT), Some(FILE), 2023);
    s.record_success(ip(CLIENT), Some(FILE), 2025);
    assert_eq!(counts(&s).2, 1);
    s.record_success(ip(CLIENT), Some(FILE), 2023);
    assert_eq!(counts(&s).2, 0);
}

#[test]
fn a_known_report_is_named_only_on_the_same_engine() {
    let dir = tempfile::tempdir().unwrap();
    {
        let s = open_on(dir.path(), "a");
        s.record_failure_kept(ip(CLIENT), Some(FILE), 2024, "R-AAAAAA", &[]);
        assert_eq!(s.known_report(FILE).as_deref(), Some("R-AAAAAA"));
    }
    let s = open_on(dir.path(), "b");
    assert_eq!(s.known_report(FILE), None);
    s.record_failure(ip(CLIENT), Some(FILE), 2024);
    assert_eq!(s.known_report(FILE), None);
    assert_eq!(counts(&s).2, 1);
}

#[test]
fn an_unopenable_file_counts_once_and_only_a_new_engine_clears_it() {
    let dir = tempfile::tempdir().unwrap();
    {
        let s = open_on(dir.path(), "a");
        for _ in 0..2 {
            s.record_success(ip(CLIENT), Some(FILE), 2024);
            s.record_unopenable(Some(FILE), 2024, "R-AAAAAA");
        }
        assert_eq!(counts(&s), (1, 0, 1, 2));
        s.record_success(ip(CLIENT), Some(FILE), 2024);
        assert_eq!(counts(&s), (1, 1, 1, 2));
    }
    let s = open_on(dir.path(), "b");
    s.record_success(ip(CLIENT), Some(FILE), 2024);
    assert_eq!(counts(&s), (1, 2, 0, 2));
}

#[test]
fn a_failure_in_between_does_not_clear_an_unopenable_file() {
    let dir = tempfile::tempdir().unwrap();
    let s = open_on(dir.path(), "a");
    s.record_success(ip(CLIENT), Some(FILE), 2024);
    s.record_unopenable(Some(FILE), 2024, "R-AAAAAA");
    s.record_failure(ip(CLIENT), Some(FILE), 2022);
    s.record_success(ip(CLIENT), Some(FILE), 2024);
    assert_eq!(counts(&s).2, 1);
}

#[test]
fn rejected_counts_the_client_only() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    s.record_rejected(ip(CLIENT));
    assert_eq!(counts(&s), (1, 0, 0, 0));
}

#[test]
fn file_id_depends_on_content_and_key() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    let (a, b, c) = (
        dir.path().join("a"),
        dir.path().join("b"),
        dir.path().join("c"),
    );
    std::fs::write(&a, b"same").unwrap();
    std::fs::write(&b, b"same").unwrap();
    std::fs::write(&c, b"other").unwrap();
    let id = s.file_id(&a).unwrap().unwrap();
    assert_eq!(id.len(), 32);
    assert_eq!(Some(id.clone()), s.file_id(&b).unwrap());
    assert_ne!(Some(id.clone()), s.file_id(&c).unwrap());
    let other = tempfile::tempdir().unwrap();
    let s2 = open(other.path());
    assert_ne!(Some(id), s2.file_id(&a).unwrap());
}

#[test]
fn failed_files_survive_a_reopen_and_older_files_still_load() {
    let dir = tempfile::tempdir().unwrap();
    seed(dir.path(), VALID);
    {
        let s = open_on(dir.path(), "a");
        assert_eq!(counts(&s), (1, 4, 2, 1));
        s.record_failure(ip(CLIENT), Some(FILE), 2024);
        assert_eq!(counts(&s).2, 3);
    }
    let s = open_on(dir.path(), "a");
    s.record_failure(ip(CLIENT), Some(FILE), 2024);
    assert_eq!(counts(&s).2, 3);
}

#[test]
fn a_bad_failed_files_key_makes_the_statistics_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let bad = VALID.replace(
        r#""people":"#,
        r#""failed_files":{"xyz":{"target":2024,"engine":"a"}},"people":"#,
    );
    seed(dir.path(), &bad);
    assert_eq!(open(dir.path()).snapshot(), None);
}

const OTHER: &str = "ffeeddccbbaa99887766554433221100";

fn kept(s: &Stats, file: Option<&str>, code: &str) {
    s.record_failure_kept(ip(CLIENT), file, 2024, code, &[]);
}

#[test]
fn first_failure_with_a_report_is_failed_and_pending() {
    let dir = tempfile::tempdir().unwrap();
    let s = open_on(dir.path(), "a");
    kept(&s, Some(FILE), "R-AAAAAA");
    assert_eq!(tally(&s), (1, 1, 0));
    assert_eq!(counts(&s).3, 1, "a kept report still adds to contributed");
}

#[test]
fn first_failure_without_a_report_is_only_failed() {
    let dir = tempfile::tempdir().unwrap();
    let s = open_on(dir.path(), "a");
    s.record_failure(ip(CLIENT), Some(FILE), 2024);
    assert_eq!(tally(&s), (1, 0, 0));
}

#[test]
fn a_failing_file_with_a_new_report_after_a_deletion_is_pending_again() {
    let dir = tempfile::tempdir().unwrap();
    let s = open_on(dir.path(), "a");
    kept(&s, Some(FILE), "R-AAAAAA");
    s.forget_report("R-AAAAAA");
    assert_eq!(tally(&s), (1, 0, 0));
    assert_eq!(s.known_report(FILE), None);
    kept(&s, Some(FILE), "R-BBBBBB");
    assert_eq!(tally(&s), (1, 1, 0));
}

#[test]
fn a_report_replaced_on_a_new_build_changes_no_number() {
    let dir = tempfile::tempdir().unwrap();
    kept(&open_on(dir.path(), "a"), Some(FILE), "R-AAAAAA");
    let s = open_on(dir.path(), "b");
    assert_eq!(s.known_report(FILE), None, "another build");
    let replaced = s.open_reports_of(FILE);
    assert_eq!(replaced, ["R-AAAAAA"], "whatever the build");
    s.record_failure_kept(ip(CLIENT), Some(FILE), 2024, "R-BBBBBB", &replaced);
    assert_eq!(tally(&s), (1, 1, 0));
    assert_eq!(s.known_report(FILE).as_deref(), Some("R-BBBBBB"));
    let codes: Vec<_> = s.tracked_reports().into_iter().map(|(c, _)| c).collect();
    assert_eq!(codes, ["R-BBBBBB"]);
}

#[test]
fn forgetting_an_open_report_lowers_pending_only() {
    let dir = tempfile::tempdir().unwrap();
    let s = open_on(dir.path(), "a");
    kept(&s, Some(FILE), "R-AAAAAA");
    kept(&s, None, "R-BBBBBB");
    assert_eq!(tally(&s), (2, 2, 0));
    s.forget_report("R-AAAAAA");
    s.forget_report("R-BBBBBB");
    assert_eq!(tally(&s), (2, 0, 0));
    assert!(s.tracked_reports().is_empty());
}

#[test]
fn another_open_report_keeps_holding_the_file_when_one_goes() {
    let dir = tempfile::tempdir().unwrap();
    let s = open_on(dir.path(), "a");
    kept(&s, Some(FILE), "R-AAAAAA");
    s.record_unopenable(Some(FILE), 2024, "R-BBBBBB");
    s.forget_report("R-BBBBBB");
    assert_eq!(s.known_report(FILE).as_deref(), Some("R-AAAAAA"));
    assert_eq!(tally(&s), (1, 1, 0));
}

#[test]
fn a_new_build_replaces_every_open_report_of_the_file() {
    let dir = tempfile::tempdir().unwrap();
    {
        let s = open_on(dir.path(), "a");
        kept(&s, Some(FILE), "R-AAAAAA");
        s.record_unopenable(Some(FILE), 2024, "R-BBBBBB");
    }
    let s = open_on(dir.path(), "b");
    let replaced = s.open_reports_of(FILE);
    assert_eq!(replaced, ["R-AAAAAA", "R-BBBBBB"]);
    s.record_failure_kept(ip(CLIENT), Some(FILE), 2024, "R-CCCCCC", &replaced);
    assert_eq!(tally(&s), (1, 1, 0));
    assert_eq!(s.open_reports_of(FILE), ["R-CCCCCC"]);
}

#[test]
fn forgetting_a_report_no_longer_pending_changes_no_number() {
    let dir = tempfile::tempdir().unwrap();
    let s = open_on(dir.path(), "a");
    kept(&s, Some(FILE), "R-AAAAAA");
    s.mark_fixed("R-AAAAAA");
    kept(&s, Some(OTHER), "R-BBBBBB");
    s.record_success(ip(CLIENT), Some(OTHER), 2024);
    let before = tally(&s);
    s.forget_report("R-AAAAAA");
    s.forget_report("R-BBBBBB");
    assert_eq!(tally(&s), before);
    assert_eq!(before, (0, 0, 1));
}

#[test]
fn fixed_marker_on_a_pending_report_moves_the_file_to_fixed() {
    let dir = tempfile::tempdir().unwrap();
    let s = open_on(dir.path(), "a");
    kept(&s, Some(FILE), "R-AAAAAA");
    s.mark_fixed("R-AAAAAA");
    assert_eq!(tally(&s), (0, 0, 1));
}

#[test]
fn mark_fixed_counts_once_and_ignores_unknown_reports() {
    let dir = tempfile::tempdir().unwrap();
    let s = open_on(dir.path(), "a");
    kept(&s, Some(FILE), "R-AAAAAA");
    s.mark_fixed("R-AAAAAA");
    s.mark_fixed("R-AAAAAA");
    s.mark_fixed("R-OLDONE");
    assert_eq!(tally(&s), (0, 0, 1));
    assert_eq!(s.tracked_reports(), [("R-AAAAAA".to_string(), true)]);
}

#[test]
fn fixed_marker_after_the_file_left_the_failures_only_adds_fixed() {
    let dir = tempfile::tempdir().unwrap();
    let s = open_on(dir.path(), "a");
    kept(&s, Some(FILE), "R-AAAAAA");
    s.record_success(ip(CLIENT), Some(FILE), 2024);
    assert_eq!(tally(&s), (0, 0, 0));
    s.mark_fixed("R-AAAAAA");
    assert_eq!(tally(&s), (0, 0, 1));
}

#[test]
fn a_success_on_a_pending_file_closes_its_report() {
    let dir = tempfile::tempdir().unwrap();
    let s = open_on(dir.path(), "a");
    kept(&s, Some(FILE), "R-AAAAAA");
    s.record_success(ip(CLIENT), Some(FILE), 2024);
    assert_eq!(tally(&s), (0, 0, 0));
    assert!(s.open_reports_of(FILE).is_empty());
    assert_eq!(s.known_report(FILE), None);
}

#[test]
fn a_success_that_proves_nothing_leaves_the_report_open() {
    let dir = tempfile::tempdir().unwrap();
    let s = open_on(dir.path(), "a");
    s.record_failure_kept(ip(CLIENT), Some(FILE), 2023, "R-AAAAAA", &[]);
    s.record_success(ip(CLIENT), Some(FILE), 2025);
    assert_eq!(tally(&s), (1, 1, 0));
}

#[test]
fn a_success_on_a_failing_file_without_a_report_lowers_failed() {
    let dir = tempfile::tempdir().unwrap();
    let s = open_on(dir.path(), "a");
    s.record_failure(ip(CLIENT), Some(FILE), 2024);
    s.record_success(ip(CLIENT), Some(FILE), 2024);
    assert_eq!(tally(&s), (0, 0, 0));
}

#[test]
fn unopenable_rows_of_the_table() {
    let dir = tempfile::tempdir().unwrap();
    let s = open_on(dir.path(), "a");
    s.record_unopenable(Some(FILE), 2024, "R-AAAAAA");
    assert_eq!(tally(&s), (1, 1, 0));
    s.record_failure(ip(CLIENT), Some(OTHER), 2024);
    assert_eq!(tally(&s), (2, 1, 0));
    s.record_unopenable(Some(OTHER), 2024, "R-BBBBBB");
    assert_eq!(tally(&s), (2, 2, 0));
    s.record_unopenable(Some(OTHER), 2024, "R-CCCCCC");
    assert_eq!(tally(&s), (2, 2, 0));
}

#[test]
fn a_file_with_two_reports_is_pending_once_and_fixed_once() {
    let dir = tempfile::tempdir().unwrap();
    let s = open_on(dir.path(), "a");
    kept(&s, Some(FILE), "R-AAAAAA");
    s.record_unopenable(Some(FILE), 2024, "R-BBBBBB");
    assert_eq!(tally(&s), (1, 1, 0));
    s.mark_fixed("R-BBBBBB");
    assert_eq!(tally(&s), (0, 0, 1));
    s.mark_fixed("R-AAAAAA");
    assert_eq!(tally(&s), (0, 0, 1), "the file was already counted");
}

#[test]
fn two_reports_without_a_file_are_two_files() {
    let dir = tempfile::tempdir().unwrap();
    let s = open_on(dir.path(), "a");
    kept(&s, None, "R-AAAAAA");
    kept(&s, None, "R-BBBBBB");
    assert_eq!(tally(&s), (2, 2, 0));
    s.mark_fixed("R-AAAAAA");
    assert_eq!(tally(&s), (1, 1, 1));
    s.mark_fixed("R-BBBBBB");
    assert_eq!(tally(&s), (0, 0, 2));
}

#[test]
fn a_fixed_file_that_fails_again_is_a_new_failure() {
    let dir = tempfile::tempdir().unwrap();
    let s = open_on(dir.path(), "a");
    kept(&s, Some(FILE), "R-AAAAAA");
    s.mark_fixed("R-AAAAAA");
    assert_eq!(s.known_report(FILE), None, "a fixed report holds nothing");
    assert!(s.open_reports_of(FILE).is_empty());
    kept(&s, Some(FILE), "R-BBBBBB");
    assert_eq!(tally(&s), (1, 1, 1));
}

#[test]
fn fixed_marker_on_a_closed_report_while_the_file_fails_again() {
    let dir = tempfile::tempdir().unwrap();
    let s = open_on(dir.path(), "a");
    kept(&s, Some(FILE), "R-AAAAAA");
    s.record_success(ip(CLIENT), Some(FILE), 2024);
    kept(&s, Some(FILE), "R-BBBBBB");
    assert_eq!(tally(&s), (1, 1, 0));
    s.mark_fixed("R-AAAAAA");
    assert_eq!(tally(&s), (0, 0, 1));
    s.mark_fixed("R-BBBBBB");
    assert_eq!(tally(&s), (0, 0, 1), "one fix of one file");
}

#[test]
fn known_report_names_only_an_open_report() {
    let dir = tempfile::tempdir().unwrap();
    let s = open_on(dir.path(), "a");
    kept(&s, Some(FILE), "R-AAAAAA");
    assert_eq!(s.known_report(FILE).as_deref(), Some("R-AAAAAA"));
    s.record_success(ip(CLIENT), Some(FILE), 2024);
    s.record_failure(ip(CLIENT), Some(FILE), 2024);
    assert_eq!(s.known_report(FILE), None);
    assert!(s.open_reports_of(FILE).is_empty());
}

#[test]
fn a_file_without_the_new_fields_still_loads_and_counts_nothing_pending() {
    let dir = tempfile::tempdir().unwrap();
    let old = VALID.replace(
        r#""people":"#,
        &format!(
            r#""failed_files":{{"{FILE}":{{"target":2024,"engine":"a","report":"R-LEGACY"}}}},"people":"#
        ),
    );
    seed(dir.path(), &old);
    let s = open_on(dir.path(), "a");
    assert_eq!(tally(&s), (2, 0, 0));
    assert_eq!(s.known_report(FILE), None, "a report that is not tracked");
}

#[test]
fn the_written_file_stays_readable_by_the_previous_release() {
    let dir = tempfile::tempdir().unwrap();
    let s = open_on(dir.path(), "a");
    kept(&s, Some(FILE), "R-AAAAAA");
    s.mark_fixed("R-AAAAAA");
    kept(&s, None, "R-BBBBBB");
    let v: serde_json::Value =
        serde_json::from_slice(&std::fs::read(stats_file(dir.path())).unwrap()).unwrap();
    assert_eq!(v["version"], 1);
    assert_eq!(v["contributed"], 2);
    assert_eq!(v["fixed"], 1);
    assert_eq!(v["reports"]["R-BBBBBB"]["file"], serde_json::Value::Null);
    assert_eq!(v["reports"]["R-BBBBBB"]["open"], true);
    assert_eq!(v["reports"]["R-AAAAAA"]["fixed"], true);
}

#[test]
fn tracked_reports_survive_a_reopen() {
    let dir = tempfile::tempdir().unwrap();
    {
        let s = open_on(dir.path(), "a");
        kept(&s, Some(FILE), "R-AAAAAA");
        kept(&s, Some(OTHER), "R-BBBBBB");
        s.mark_fixed("R-BBBBBB");
    }
    let s = open_on(dir.path(), "a");
    assert_eq!(tally(&s), (1, 1, 1));
    assert_eq!(s.known_report(FILE).as_deref(), Some("R-AAAAAA"));
    s.mark_fixed("R-BBBBBB");
    assert_eq!(tally(&s), (1, 1, 1));
}

#[test]
fn engine_build_is_what_the_statistics_use() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(open_on(dir.path(), "abc").engine_build(), "abc");
}

#[test]
#[ignore = "slow; run in release"]
fn stats_perf() {
    const PEOPLE: usize = 500_000;
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    {
        let mut g = s.lock();
        let State::Available(a) = &mut *g else {
            panic!("statistics unavailable")
        };
        let key = a.key;
        for i in 0..PEOPLE as u32 {
            a.totals
                .people
                .insert(person_id(&key, IpAddr::from(i.to_be_bytes())));
        }
    }

    let started = std::time::Instant::now();
    s.record_unopenable(None, 2024, "R-AAAAAA");
    let write = started.elapsed();
    drop(s);

    let started = std::time::Instant::now();
    let s = open(dir.path());
    let read = started.elapsed();
    let size = std::fs::metadata(stats_file(dir.path())).unwrap().len();
    println!("{PEOPLE} people, {size} bytes: write {write:?}, open {read:?}");
    assert_eq!(counts(&s), (PEOPLE as u64, 0, 1, 1));
    assert!(
        write < std::time::Duration::from_secs(1),
        "write took {write:?}"
    );
    assert!(
        read < std::time::Duration::from_secs(2),
        "open took {read:?}"
    );
}
