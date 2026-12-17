//! Thread-safe usage statistics service with lock-free reader publication.

use super::model::{
    Available, FailedFile, Snapshot, State, close_reports_of, open_reports, snapshot_of, track,
};
use super::persistence::{file_id, load, person_id, write_totals};
use chrono::{DateTime, Utc};
use std::io;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

/// The usage statistics of one data directory. Every change is written to disk before the
/// call returns; a failed write is logged and never reaches the caller.
pub struct Stats {
    dir: PathBuf,
    state: Mutex<State>,
    /// What `/api/stats` serves. Replaced after each write attempt, under its own lock, so that
    /// readers never wait for a write to the disk.
    published: Mutex<Option<Snapshot>>,
    /// Identifies the running engine build, so that a new build gets a new chance at old files.
    engine: String,
}

impl Stats {
    /// Opens (or starts) the statistics under `dir`. Never fails: files that cannot be read or
    /// are not valid are left untouched and the statistics become unavailable.
    pub fn open(dir: PathBuf, now: DateTime<Utc>) -> Stats {
        let state = match load(&dir, now) {
            Ok(a) => State::Available(Box::new(a)),
            Err(reason) => {
                tracing::error!(
                    dir = %dir.display(),
                    "usage statistics unavailable until the files are fixed or removed and the server restarts: {reason}"
                );
                State::Unavailable
            }
        };
        let published = Mutex::new(snapshot_of(&state));
        Stats {
            dir,
            state: Mutex::new(state),
            published,
            engine: String::new(),
        }
    }

    /// Sets what identifies the running engine build.
    pub fn with_engine_build(mut self, engine: String) -> Stats {
        self.engine = engine;
        self
    }

    /// What identifies the running engine build.
    pub fn engine_build(&self) -> &str {
        &self.engine
    }

    /// The stored identity of a file: a keyed hash of its content, or `None` while unavailable.
    pub fn file_id(&self, path: &Path) -> io::Result<Option<String>> {
        let key = match &*self.lock() {
            State::Available(a) => a.key,
            State::Unavailable => return Ok(None),
        };
        file_id(&key, path).map(Some)
    }

    /// Counts a finished conversion and the client it came from.
    pub fn record_success(&self, ip: IpAddr, file: Option<&str>, target: u16) {
        let engine = &self.engine;
        self.change(|a| apply_success(a, engine, ip, file, target));
    }

    /// The report that already holds this file under the current engine build and still waits for a fix.
    pub fn known_report(&self, file: &str) -> Option<String> {
        match &*self.lock() {
            State::Available(a) => a
                .totals
                .failed_files
                .get(file)
                .filter(|f| f.engine == self.engine)
                .and_then(|f| f.report.clone())
                .filter(|code| a.totals.reports.get(code).is_some_and(|r| r.open)),
            State::Unavailable => None,
        }
    }

    /// The reports of this file that wait for a fix, whatever engine build made them, sorted.
    pub fn open_reports_of(&self, file: &str) -> Vec<String> {
        match &*self.lock() {
            State::Available(a) => open_reports(&a.totals, file),
            State::Unavailable => Vec::new(),
        }
    }

    /// The tracked reports as `(code, fixed)`, sorted by code.
    pub fn tracked_reports(&self) -> Vec<(String, bool)> {
        let g = self.lock();
        let State::Available(a) = &*g else {
            return Vec::new();
        };
        let mut all: Vec<_> = a
            .totals
            .reports
            .iter()
            .map(|(code, r)| (code.clone(), r.fixed))
            .collect();
        all.sort();
        all
    }

    /// Counts a failed conversion and the client it came from.
    pub fn record_failure(&self, ip: IpAddr, file: Option<&str>, target: u16) {
        let engine = &self.engine;
        self.change(|a| count_failure(a, engine, ip, file, target));
    }

    /// Counts a failed conversion and tracks the new report that keeps its file.
    pub fn record_failure_kept(
        &self,
        ip: IpAddr,
        file: Option<&str>,
        target: u16,
        code: &str,
        replaced: &[String],
    ) {
        let engine = &self.engine;
        self.change(|a| apply_failure_kept(a, engine, ip, file, target, code, replaced));
    }

    /// Counts the client of a conversion that was rejected rather than failing in the engine.
    pub fn record_rejected(&self, ip: IpAddr) {
        self.change(|a| {
            a.totals.people.insert(person_id(&a.key, ip));
        });
    }

    /// Moves one success to failed and tracks the new `does_not_open` report in a single write.
    pub fn record_unopenable(&self, file: Option<&str>, target: u16, code: &str) {
        let engine = &self.engine;
        self.change(|a| apply_unopenable(a, engine, file, target, code));
    }

    /// Counts a `FIXED.md` found on a tracked report once, clearing the file from failures.
    pub fn mark_fixed(&self, code: &str) {
        self.change(|a| apply_mark_fixed(a, code));
    }

    /// Stops tracking a report whose directory is gone.
    pub fn forget_report(&self, code: &str) {
        self.change(|a| apply_forget_report(a, code));
    }

    /// The current totals, or `None` while the statistics are unavailable.
    pub fn snapshot(&self) -> Option<Snapshot> {
        self.published
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn change(&self, f: impl FnOnce(&mut Available)) {
        let mut g = self.lock();
        let State::Available(a) = &mut *g else { return };
        f(a);
        persist_available(&self.dir, a);
        *self.published.lock().unwrap_or_else(|e| e.into_inner()) = snapshot_of(&g);
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn persist_available(dir: &Path, a: &mut Available) {
    match write_totals(dir, &a.totals) {
        Ok(()) => log_recovered(a),
        Err(e) => {
            tracing::warn!(error = ?e.kind(), "could not write usage statistics; kept in memory");
            a.dirty = true;
        }
    }
}

fn log_recovered(a: &mut Available) {
    if a.dirty {
        tracing::info!("usage statistics written again");
    }
    a.dirty = false;
}

fn apply_success(a: &mut Available, engine: &str, ip: IpAddr, file: Option<&str>, target: u16) {
    a.totals.succeeded += 1;
    a.totals.people.insert(person_id(&a.key, ip));
    let Some(file) = file else { return };
    let cleared = a
        .totals
        .failed_files
        .get(file)
        .is_some_and(|f| target <= f.target && (!f.unopenable || f.engine != engine));
    if cleared {
        a.totals.failed_files.remove(file);
        a.totals.failed = a.totals.failed.saturating_sub(1);
        close_reports_of(&mut a.totals, file);
    }
}

fn apply_failure_kept(
    a: &mut Available,
    engine: &str,
    ip: IpAddr,
    file: Option<&str>,
    target: u16,
    code: &str,
    replaced: &[String],
) {
    count_failure(a, engine, ip, file, target);
    a.totals.contributed += 1;
    for old in replaced {
        a.totals.reports.remove(old);
    }
    track(&mut a.totals, file, code);
}

fn apply_unopenable(a: &mut Available, engine: &str, file: Option<&str>, target: u16, code: &str) {
    a.totals.succeeded = a.totals.succeeded.saturating_sub(1);
    a.totals.contributed += 1;
    let Some(file) = file else {
        a.totals.failed += 1;
        track(&mut a.totals, None, code);
        return;
    };
    let entry = FailedFile {
        target,
        engine: engine.to_string(),
        unopenable: true,
        report: None,
    };
    match a.totals.failed_files.get_mut(file) {
        Some(f) => {
            let newest = f.target.max(target);
            *f = entry;
            f.target = newest;
        }
        None => {
            a.totals.failed += 1;
            a.totals.failed_files.insert(file.to_string(), entry);
        }
    }
    track(&mut a.totals, Some(file), code);
}

fn apply_mark_fixed(a: &mut Available, code: &str) {
    let t = &mut a.totals;
    let Some(report) = t.reports.get(code).filter(|r| !r.fixed).cloned() else {
        return;
    };
    let was_failing = match &report.file {
        Some(file) => t.failed_files.remove(file).is_some(),
        None => report.open,
    };
    if was_failing {
        t.failed = t.failed.saturating_sub(1);
    }
    t.fixed += 1;
    for (other, r) in &mut t.reports {
        if other == code || (report.file.is_some() && r.file == report.file) {
            r.open = false;
            r.fixed = true;
        }
    }
}

fn apply_forget_report(a: &mut Available, code: &str) {
    let Some(file) = a.totals.reports.remove(code).and_then(|r| r.file) else {
        return;
    };
    let next = open_reports(&a.totals, &file).into_iter().next();
    if let Some(f) = a.totals.failed_files.get_mut(&file)
        && f.report.as_deref() == Some(code)
    {
        f.report = next;
    }
}

fn count_failure(a: &mut Available, engine: &str, ip: IpAddr, file: Option<&str>, target: u16) {
    a.totals.people.insert(person_id(&a.key, ip));
    let Some(file) = file else {
        a.totals.failed += 1;
        return;
    };
    match a.totals.failed_files.get_mut(file) {
        Some(f) => {
            f.target = f.target.max(target);
            if f.engine != engine {
                f.engine = engine.to_string();
                f.report = None;
                f.unopenable = false;
            }
        }
        None => {
            a.totals.failed += 1;
            a.totals.failed_files.insert(
                file.to_string(),
                FailedFile {
                    target,
                    engine: engine.to_string(),
                    unopenable: false,
                    report: None,
                },
            );
        }
    }
}
