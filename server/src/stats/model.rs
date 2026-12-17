//! Domain models and pure state transitions for usage statistics.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

pub(crate) const VERSION: u32 = 1;
pub(crate) const STATS_FILE: &str = "stats.json";
pub(crate) const KEY_FILE: &str = "key";
pub(crate) const KEY_BYTES: usize = 32;
/// Bytes of the keyed hash kept per client: 128 bits, rendered as 32 hex characters.
pub(crate) const PERSON_BYTES: usize = 16;

/// A file that still fails. What a failure proves goes one way: a file failing on the way to
/// `target` also fails on the way to anything older, so only a success at `target` or older
/// clears it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FailedFile {
    /// The newest target it failed for.
    pub(crate) target: u16,
    /// The engine build it last failed on.
    pub(crate) engine: String,
    /// It converted, but was reported as not opening in Revit.
    #[serde(default)]
    pub(crate) unopenable: bool,
    /// The report holding this file, made while `engine` was running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) report: Option<String>,
}

/// A report the statistics follow. It never holds a file name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TrackedReport {
    /// The file it holds, or `None` when the file could not be identified: such a report counts
    /// as a file of its own.
    pub(crate) file: Option<String>,
    /// The file still fails and this report waits for a fix.
    pub(crate) open: bool,
    /// A `FIXED.md` was counted, for this report or for another report of its file.
    pub(crate) fixed: bool,
}

/// The public totals served by `/api/stats`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Snapshot {
    pub since: String,
    pub people: u64,
    pub succeeded: u64,
    pub failed: u64,
    pub pending: u64,
    pub fixed: u64,
}

/// `stats.json` as read from disk.
#[derive(Deserialize)]
pub(crate) struct StatsFile {
    pub(crate) version: u32,
    pub(crate) since: String,
    pub(crate) succeeded: u64,
    pub(crate) failed: u64,
    pub(crate) contributed: u64,
    pub(crate) people: Vec<String>,
    #[serde(default)]
    pub(crate) failed_files: HashMap<String, FailedFile>,
    #[serde(default)]
    pub(crate) fixed: u64,
    #[serde(default)]
    pub(crate) reports: HashMap<String, TrackedReport>,
}

/// `stats.json` as written: borrows the in-memory totals instead of copying the people set.
#[derive(Serialize)]
pub(crate) struct StatsFileOut<'a> {
    pub(crate) version: u32,
    pub(crate) since: &'a str,
    pub(crate) succeeded: u64,
    pub(crate) failed: u64,
    pub(crate) contributed: u64,
    pub(crate) people: &'a HashSet<String>,
    pub(crate) failed_files: &'a HashMap<String, FailedFile>,
    pub(crate) fixed: u64,
    pub(crate) reports: &'a HashMap<String, TrackedReport>,
}

pub(crate) struct Totals {
    pub(crate) since: String,
    pub(crate) succeeded: u64,
    pub(crate) failed: u64,
    pub(crate) contributed: u64,
    pub(crate) people: HashSet<String>,
    pub(crate) failed_files: HashMap<String, FailedFile>,
    pub(crate) fixed: u64,
    pub(crate) reports: HashMap<String, TrackedReport>,
}

pub(crate) struct Available {
    pub(crate) totals: Totals,
    pub(crate) key: [u8; KEY_BYTES],
    /// The last write failed. Every change writes all totals anyway; this only decides whether
    /// a successful write is logged as a recovery.
    pub(crate) dirty: bool,
}

/// Running totals, or nothing when the files on disk could not be trusted. There is no way
/// back from `Unavailable` while running: the operator fixes or removes the files and restarts.
pub(crate) enum State {
    Available(Box<Available>),
    Unavailable,
}

/// Starts tracking a report that waits for a fix, and names it as the file's report.
pub(crate) fn track(t: &mut Totals, file: Option<&str>, code: &str) {
    t.reports.insert(
        code.to_string(),
        TrackedReport {
            file: file.map(str::to_string),
            open: true,
            fixed: false,
        },
    );
    if let Some(f) = file.and_then(|file| t.failed_files.get_mut(file)) {
        f.report = Some(code.to_string());
    }
}

pub(crate) fn open_reports(t: &Totals, file: &str) -> Vec<String> {
    let mut codes: Vec<String> = t
        .reports
        .iter()
        .filter(|(_, r)| r.open && r.file.as_deref() == Some(file))
        .map(|(code, _)| code.clone())
        .collect();
    codes.sort();
    codes
}

/// The reports of a file that left the failures no longer wait for a fix.
pub(crate) fn close_reports_of(t: &mut Totals, file: &str) {
    for r in t.reports.values_mut() {
        if r.file.as_deref() == Some(file) {
            r.open = false;
        }
    }
}

/// The different files with a report waiting for a fix. A report without a file is its own file.
pub(crate) fn pending(t: &Totals) -> u64 {
    let open = t.reports.iter().filter(|(_, r)| r.open);
    let files: HashSet<&str> = open
        .map(|(code, r)| r.file.as_deref().unwrap_or(code))
        .collect();
    files.len() as u64
}

pub(crate) fn snapshot_of(state: &State) -> Option<Snapshot> {
    match state {
        State::Available(a) => Some(Snapshot {
            since: a.totals.since.clone(),
            people: a.totals.people.len() as u64,
            succeeded: a.totals.succeeded,
            failed: a.totals.failed,
            pending: pending(&a.totals),
            fixed: a.totals.fixed,
        }),
        State::Unavailable => None,
    }
}
