//! Report retention policy: 7-day TTL, 20 GiB size cap, and `FIXED.md` counting before deletion.

use super::storage::{Meta, REPORT_DOES_NOT_OPEN};
use crate::stats::Stats;
use chrono::{DateTime, Duration, Utc};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub(crate) const FIXED_MARKER: &str = "FIXED.md";

/// One retention pass: counts every new `FIXED.md` first, deletes aged or over-cap reports,
/// then stops tracking reports that are gone.
pub(crate) fn retain_reports(
    root: &Path,
    ttl: Duration,
    max_bytes: u64,
    stats: &Stats,
    now: DateTime<Utc>,
) {
    for (code, fixed) in stats.tracked_reports() {
        if !fixed && root.join(&code).join(FIXED_MARKER).is_file() {
            stats.mark_fixed(&code);
        }
    }
    enforce_limits(root, ttl, max_bytes, now);
    for (code, _) in stats.tracked_reports() {
        if !root.join(&code).is_dir() {
            stats.forget_report(&code);
        }
    }
}

/// Deletes reports older than `ttl`, then the oldest reports until total size fits `max_bytes`.
pub(crate) fn enforce_limits(root: &Path, ttl: Duration, max_bytes: u64, now: DateTime<Utc>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut all: Vec<(DateTime<Utc>, u64, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let at = made_at(&path).unwrap_or(now);
        if now - at > ttl {
            remove_dir(&path);
            continue;
        }
        all.push((at, dir_size(&path), path));
    }
    all.sort_by_key(|(at, _, _)| *at);
    let mut total: u64 = all.iter().map(|(_, size, _)| size).sum();
    for (_, size, path) in all {
        if total <= max_bytes {
            break;
        }
        remove_dir(&path);
        total -= size;
    }
}

/// When the report was made: from `meta.json` (`reported_at` for `does_not_open`,
/// `failed_at` for failure reports), else the directory's modification time.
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

pub(crate) fn dir_size(dir: &Path) -> u64 {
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
