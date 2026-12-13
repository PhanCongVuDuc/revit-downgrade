//! Reports: files kept to fix what went wrong, for 7 days within a size cap.
//!
//! A report is one of two types, named by `report_type` in its `meta.json`:
//!
//! - `failed`: a failed conversion, kept without the user doing anything. The directory holds
//!   `input.<ext>`, `log.jsonl` (when present) and `meta.json`. Reports written before
//!   `report_type` existed are of this type.
//! - `does_not_open`: a converted file the user could not open in Revit. The directory holds the
//!   original sent again as `input.<ext>`, a copy of the converted file as `output.<ext>` and of
//!   `log.jsonl` (each when still present), and `meta.json`.
//!
//! The metadata never contains the original file name or the uploader's address. Nothing in the
//! HTTP API reads reports back.
//!
//! Marking a report fixed is done by hand: a `FIXED.md` in its directory, placed after the file
//! was opened in Revit. `Reports::retain` counts it, before anything is deleted.

use crate::jobs::Job;
use crate::model::ErrorKind;
use crate::stats::Stats;
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

const GIB: u64 = 1024 * 1024 * 1024;
const CODE_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const CODE_LEN: usize = 6;
const FIXED_MARKER: &str = "FIXED.md";

#[derive(Debug)]
pub struct Reports {
    dir: PathBuf,
    max_bytes: u64,
    ttl: Duration,
    /// See `Reports::exclusive`.
    creating: Mutex<()>,
}

/// `report_type` of a failed conversion; also what a `meta.json` without the field means.
pub const REPORT_FAILED: &str = "failed";
/// `report_type` of a converted file that does not open in Revit.
pub const REPORT_DOES_NOT_OPEN: &str = "does_not_open";

const DELETE_TOKEN_HASH_FILE: &str = "delete_token.sha256";

/// Metadata for a report committed from the desktop application.
pub struct DesktopReportInput<'a> {
    pub report_type: &'a str,
    pub engine_version: &'a str,
    pub kind_ext: &'a str,
    pub year: Option<u16>,
    pub target: Option<u16>,
    pub error_kind: Option<&'a str>,
    pub note: Option<&'a str>,
    pub input_path: &'a Path,
    pub output_path: Option<&'a Path>,
    pub log_path: Option<&'a Path>,
    pub delete_token_sha256: &'a str,
}

/// Result of attempting to delete a desktop report with a bearer delete token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteByTokenOutcome {
    Deleted,
    NotFound,
    Forbidden,
}

/// `meta.json`. `kind` is the file extension, never the report type. Fields a report type does
/// not use are left out.
#[derive(Serialize, Deserialize)]
struct Meta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    report_type: Option<String>,
    engine_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    failed_at: Option<String>,
    kind: String,
    size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    year: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    done_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reported_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    /// The user said the file opens in Revit after the first check could not read it. Left out when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    confirmed_opens_in_revit: bool,
}

fn rfc3339(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn write_meta(dir: &Path, meta: &Meta) -> io::Result<()> {
    let text = serde_json::to_vec_pretty(meta).map_err(io::Error::other)?;
    fs::write(dir.join("meta.json"), text)
}

impl Reports {
    /// Reports under `dir`: 20 GiB in total, 7 days each.
    pub fn new(dir: PathBuf) -> Reports {
        Reports::with_limits(dir, 20 * GIB, Duration::days(7))
    }

    pub fn with_limits(dir: PathBuf, max_bytes: u64, ttl: Duration) -> Reports {
        Reports {
            dir,
            max_bytes,
            ttl,
            creating: Mutex::new(()),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Held while deciding whether a file needs a report, making it and counting it: jobs of one
    /// file can fail at the same moment, and the file is kept once. Moving a file is a rename, so
    /// this is short, but it touches the disk: call it off the async threads.
    pub fn exclusive(&self) -> MutexGuard<'_, ()> {
        self.creating.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The report made under this engine build that holds this file, if it is still there.
    pub fn holding(&self, stats: &Stats, file: &str) -> Option<String> {
        stats.known_report(file).filter(|code| self.exists(code))
    }

    /// True while the report's directory is there.
    pub fn exists(&self, code: &str) -> bool {
        self.dir.join(code).is_dir()
    }

    /// True when the report has been marked fixed.
    pub fn has_fixed_marker(&self, code: &str) -> bool {
        self.dir.join(code).join(FIXED_MARKER).is_file()
    }

    /// Deletes a report. One that is already gone counts as deleted.
    pub fn remove(&self, code: &str) -> io::Result<()> {
        match fs::remove_dir_all(self.dir.join(code)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Moves the failed job's input (and log, if any) into a new report and returns its code.
    /// `kind` is passed in because a report is made before the job shows its error.
    pub fn create(
        &self,
        job: &Job,
        input_path: &Path,
        log_path: &Path,
        engine_version: &str,
        kind: ErrorKind,
        now: DateTime<Utc>,
    ) -> io::Result<String> {
        fs::create_dir_all(&self.dir)?;
        let (code, dir) = self.new_dir()?;
        let result = self.fill(&dir, job, input_path, log_path, engine_version, kind, now);
        if result.is_err() {
            // What was already moved goes back: the job holds it until it expires.
            let input = dir.join(format!("input.{}", job.kind.ext()));
            for (moved, back) in [
                (input.as_path(), input_path),
                (&dir.join("log.jsonl"), log_path),
            ] {
                if moved.exists() && !back.exists() {
                    let _ = move_file(moved, back);
                }
            }
            let _ = fs::remove_dir_all(&dir);
        }
        result.map(|()| code)
    }

    /// Makes a `does_not_open` report for a finished job and returns its code: moves the original
    /// the user sent again (`report_input`), and copies the converted file and the log so that
    /// the job's download keeps working. A missing output or log is skipped; a missing
    /// `report_input` fails with `NotFound` and leaves nothing behind. On any failure the report
    /// directory is removed and `report_input` is left in place.
    #[allow(clippy::too_many_arguments)]
    pub fn create_unopenable(
        &self,
        job: &Job,
        report_input: &Path,
        output_path: &Path,
        log_path: &Path,
        note: Option<&str>,
        engine_version: &str,
        done_at: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> io::Result<String> {
        fs::create_dir_all(&self.dir)?;
        let (code, dir) = self.new_dir()?;
        let ext = job.kind.ext();
        let input = dir.join(format!("input.{ext}"));
        let result = (|| {
            let size = fs::metadata(report_input)?.len();
            // The copies come first and the original is moved last, so that a failed copy (a full
            // disk) leaves the original where it was for a retry.
            copy_if_present(output_path, &dir.join(format!("output.{ext}")))?;
            copy_if_present(log_path, &dir.join("log.jsonl"))?;
            move_file(report_input, &input)?;
            let meta = Meta {
                report_type: Some(REPORT_DOES_NOT_OPEN.into()),
                engine_version: engine_version.to_string(),
                error_kind: None,
                failed_at: None,
                kind: ext.to_string(),
                size,
                year: Some(job.year),
                target: Some(job.target),
                done_at: Some(rfc3339(done_at)),
                reported_at: Some(rfc3339(now)),
                note: note.map(str::to_string),
                confirmed_opens_in_revit: job.confirmed_opens_in_revit,
            };
            write_meta(&dir, &meta)
        })();
        if result.is_err() {
            // Give the original back when it was already moved (only `meta.json` failed).
            if input.is_file() && !report_input.exists() {
                let _ = move_file(&input, report_input);
            }
            let _ = fs::remove_dir_all(&dir);
        }
        result.map(|()| code)
    }

    /// Commits a staged desktop report (`failed` or `does_not_open`) into the shared reports
    /// directory, storing `meta.json` (with no original file name or IP) and `delete_token.sha256`.
    pub fn commit_desktop_report(
        &self,
        spec: &DesktopReportInput<'_>,
        now: DateTime<Utc>,
    ) -> io::Result<String> {
        fs::create_dir_all(&self.dir)?;
        let (code, dir) = self.new_dir()?;
        let ext = spec.kind_ext;
        let result = (|| {
            let size = fs::metadata(spec.input_path)?.len();
            move_file(spec.input_path, &dir.join(format!("input.{ext}")))?;
            if let Some(out) = spec.output_path
                && out.is_file()
            {
                move_file(out, &dir.join(format!("output.{ext}")))?;
            }
            if let Some(log) = spec.log_path
                && log.is_file()
            {
                move_file(log, &dir.join("log.jsonl"))?;
            }
            let is_dno = spec.report_type == REPORT_DOES_NOT_OPEN;
            let ts = rfc3339(now);
            let meta = Meta {
                report_type: Some(spec.report_type.to_string()),
                engine_version: spec.engine_version.to_string(),
                error_kind: if is_dno {
                    None
                } else {
                    spec.error_kind.map(str::to_string)
                },
                failed_at: if is_dno { None } else { Some(ts.clone()) },
                kind: ext.to_string(),
                size,
                year: spec.year,
                target: spec.target,
                done_at: None,
                reported_at: if is_dno { Some(ts) } else { None },
                note: spec.note.map(str::to_string),
                confirmed_opens_in_revit: false,
            };
            write_meta(&dir, &meta)?;
            fs::write(dir.join(DELETE_TOKEN_HASH_FILE), spec.delete_token_sha256)
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&dir);
        }
        result.map(|()| code)
    }

    /// Verifies the SHA-256 hash of `delete_token` in constant time and removes the report on match.
    pub fn remove_with_delete_token(
        &self,
        code: &str,
        provided_sha256_hex: &str,
    ) -> io::Result<DeleteByTokenOutcome> {
        if code.is_empty()
            || code.contains('/')
            || code.contains('\\')
            || code.contains("..")
        {
            return Ok(DeleteByTokenOutcome::NotFound);
        }
        let dir = self.dir.join(code);
        if !dir.is_dir() {
            return Ok(DeleteByTokenOutcome::NotFound);
        }
        let stored = match fs::read_to_string(dir.join(DELETE_TOKEN_HASH_FILE)) {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(DeleteByTokenOutcome::Forbidden);
            }
            Err(e) => return Err(e),
        };
        if !constant_time_eq(stored.trim().as_bytes(), provided_sha256_hex.as_bytes()) {
            return Ok(DeleteByTokenOutcome::Forbidden);
        }
        self.remove(code)?;
        Ok(DeleteByTokenOutcome::Deleted)
    }

    /// Picks an unused code and creates its directory.
    fn new_dir(&self) -> io::Result<(String, PathBuf)> {
        for _ in 0..100 {
            let mut raw = [0u8; CODE_LEN];
            getrandom::fill(&mut raw).map_err(|e| io::Error::other(e.to_string()))?;
            let tail: String = raw
                .iter()
                .map(|b| CODE_ALPHABET[usize::from(b & 31)] as char)
                .collect();
            let code = format!("R-{tail}");
            let dir = self.dir.join(&code);
            match fs::create_dir(&dir) {
                Ok(()) => return Ok((code, dir)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::other("no free report code"))
    }

    #[allow(clippy::too_many_arguments)]
    fn fill(
        &self,
        dir: &Path,
        job: &Job,
        input_path: &Path,
        log_path: &Path,
        engine_version: &str,
        kind: ErrorKind,
        now: DateTime<Utc>,
    ) -> io::Result<()> {
        let ext = job.kind.ext();
        let size = fs::metadata(input_path)?.len();
        move_file(input_path, &dir.join(format!("input.{ext}")))?;
        match move_file(log_path, &dir.join("log.jsonl")) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let meta = Meta {
            report_type: Some(REPORT_FAILED.into()),
            engine_version: engine_version.to_string(),
            error_kind: Some(kind.as_str().to_string()),
            failed_at: Some(rfc3339(now)),
            kind: ext.to_string(),
            size,
            year: Some(job.year),
            target: Some(job.target),
            done_at: None,
            reported_at: None,
            note: None,
            confirmed_opens_in_revit: job.confirmed_opens_in_revit,
        };
        write_meta(dir, &meta)
    }

    /// One retention pass over the reports, in this order: counts every new `FIXED.md` of a tracked
    /// report, deletes what is too old or over the size cap, then stops tracking the reports that
    /// are gone, however they went. Reports not tracked (older ones, or made while the statistics
    /// were unavailable) are only deleted.
    pub fn retain(&self, stats: &Stats, now: DateTime<Utc>) {
        for (code, fixed) in stats.tracked_reports() {
            if !fixed && self.has_fixed_marker(&code) {
                stats.mark_fixed(&code);
            }
        }
        self.enforce(now);
        for (code, _) in stats.tracked_reports() {
            if !self.exists(&code) {
                stats.forget_report(&code);
            }
        }
    }

    /// Deletes reports older than the time limit, then the oldest ones until the total fits. Only
    /// `retain` calls this: anything else could delete a `FIXED.md` that was not counted yet.
    fn enforce(&self, now: DateTime<Utc>) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        let mut all: Vec<(DateTime<Utc>, u64, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let at = made_at(&path).unwrap_or(now);
            if now - at > self.ttl {
                remove_dir(&path);
                continue;
            }
            all.push((at, dir_size(&path), path));
        }
        all.sort_by_key(|(at, _, _)| *at);
        let mut total: u64 = all.iter().map(|(_, size, _)| size).sum();
        for (_, size, path) in all {
            if total <= self.max_bytes {
                break;
            }
            remove_dir(&path);
            total -= size;
        }
    }
}

/// When the report was made: from `meta.json` (`reported_at` for a `does_not_open` report,
/// `failed_at` for a failure report), else the directory's modification time.
fn made_at(dir: &Path) -> Option<DateTime<Utc>> {
    let from_meta = fs::read(dir.join("meta.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Meta>(&b).ok())
        .and_then(|m| {
            if m.report_type.as_deref() == Some(REPORT_DOES_NOT_OPEN) {
                m.reported_at
            } else {
                m.failed_at
            }
        })
        .and_then(|t| DateTime::parse_from_rfc3339(&t).ok())
        .map(|t| t.with_timezone(&Utc));
    from_meta.or_else(|| {
        fs::metadata(dir)
            .and_then(|m| m.modified())
            .ok()
            .map(DateTime::<Utc>::from)
    })
}

fn dir_size(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => dir_size(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

fn remove_dir(path: &Path) {
    if let Err(e) = fs::remove_dir_all(path)
        && e.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(error = ?e.kind(), "could not remove a report");
    }
}

/// Copies `from` to `to`; a missing `from` is not an error.
fn copy_if_present(from: &Path, to: &Path) -> io::Result<()> {
    match fs::copy(from, to) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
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

/// Renames, or copies and deletes when the two paths are on different devices.
fn move_file(from: &Path, to: &Path) -> io::Result<()> {
    if fs::rename(from, to).is_ok() {
        return Ok(());
    }
    if !from.exists() {
        return Err(io::ErrorKind::NotFound.into());
    }
    fs::copy(from, to)?;
    fs::remove_file(from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::{Clock, ManualClock};
    use crate::jobs::{JobStore, NewJob};
    use crate::model::{ErrorKind, FileKind};
    use std::sync::Arc;

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000, 0).unwrap()
    }

    /// Writes a report directory by hand with the given age and payload size.
    fn fake_report(reports: &Reports, code: &str, age: Duration, bytes: usize) {
        let dir = reports.dir().join(code);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("input.rvt"), vec![0u8; bytes]).unwrap();
        // Written as reports made before `report_type` existed.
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
        // The directory was just made, so a far-future "now" makes it old.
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
        fs::write(store.input_path(&job), b"12345").unwrap();
        fs::write(store.log_path(&job), b"{}\n").unwrap();
        store.mark_uploaded(&job.id);
        store.take_next().unwrap();
        let job = store.get(&job.id).unwrap();
        (store, job)
    }

    #[test]
    fn meta_json_has_no_name_or_ip() {
        let d = tempfile::tempdir().unwrap();
        let (store, job) = failed_job(d.path());
        let r = Reports::new(d.path().join("reports"));
        let code = r
            .create(
                &job,
                &store.input_path(&job),
                &store.log_path(&job),
                "engine 1.2.3",
                ErrorKind::Corrupt,
                store_now(),
            )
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
        assert!(!store.input_path(&job).exists());
        assert!(!store.log_path(&job).exists());
    }

    fn store_now() -> DateTime<Utc> {
        ManualClock::new(now()).now()
    }

    #[test]
    fn code_uses_crockford_alphabet() {
        let d = tempfile::tempdir().unwrap();
        let r = Reports::new(d.path().to_path_buf());
        for _ in 0..50 {
            let (code, dir) = r.new_dir().unwrap();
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
        fs::remove_file(store.log_path(&job)).unwrap();
        let r = Reports::new(d.path().join("reports"));
        let code = r
            .create(
                &job,
                &store.input_path(&job),
                &store.log_path(&job),
                "e",
                ErrorKind::Failed,
                now(),
            )
            .unwrap();
        assert!(!r.dir().join(&code).join("log.jsonl").exists());
        assert!(r.dir().join(&code).join("input.rvt").is_file());
    }

    #[test]
    fn create_missing_input_leaves_nothing_behind() {
        let d = tempfile::tempdir().unwrap();
        let (store, job) = failed_job(d.path());
        fs::remove_file(store.input_path(&job)).unwrap();
        let r = Reports::new(d.path().join("reports"));
        let err = r
            .create(
                &job,
                &store.input_path(&job),
                &store.log_path(&job),
                "e",
                ErrorKind::Failed,
                now(),
            )
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert_eq!(fs::read_dir(r.dir()).unwrap().count(), 0);
    }

    /// A finished job with its converted file, its log and a re-uploaded original on disk.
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
        fs::write(store.input_path(&job), b"12345").unwrap();
        store.mark_uploaded(&job.id);
        store.take_next().unwrap();
        fs::remove_file(store.input_path(&job)).unwrap();
        fs::write(store.output_path(&job), b"converted").unwrap();
        fs::write(store.log_path(&job), b"{}\n").unwrap();
        store.finish_done(&job.id, Vec::new(), 9);
        let job = store.get(&job.id).unwrap();
        let report_input = store.job_dir(&job).join("report-input.rvt");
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
        r.create_unopenable(
            job,
            report_input,
            &store.output_path(job),
            &store.log_path(job),
            note,
            "engine 1.2.3",
            job.finished_at.unwrap(),
            now() + Duration::minutes(40),
        )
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
            fs::read(store.output_path(&job)).unwrap(),
            b"converted",
            "the converted file stays downloadable"
        );
        assert_eq!(fs::read(dir.join("log.jsonl")).unwrap(), b"{}\n");
        assert!(store.log_path(&job).exists());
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
        fs::remove_file(store.output_path(&job)).unwrap();
        fs::remove_file(store.log_path(&job)).unwrap();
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
        // An output path that cannot be copied (a directory) stands for a full disk.
        fs::remove_file(store.output_path(&job)).unwrap();
        fs::create_dir(store.output_path(&job)).unwrap();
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
        // A cap that holds everything but the copied output: the report must go.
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
        // The directory was made just now, years after reported_at: only meta.json gives the age.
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
        // A file in the place of the directory cannot be removed as one.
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
}
