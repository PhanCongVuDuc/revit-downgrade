//! Report file storage, metadata serialization, and atomic rollback helpers.

use crate::jobs::Job;
use crate::model::ErrorKind;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub(crate) const CODE_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const CODE_LEN: usize = 6;

/// `report_type` of a failed conversion; also what a `meta.json` without the field means.
pub const REPORT_FAILED: &str = "failed";
/// `report_type` of a converted file that does not open in Revit.
pub const REPORT_DOES_NOT_OPEN: &str = "does_not_open";

/// Value object bundling parameters for saving a failed-conversion report.
pub struct ReportSaveRequest<'a> {
    pub job: &'a Job,
    pub input_path: &'a Path,
    pub log_path: &'a Path,
    pub engine_version: &'a str,
    pub kind: ErrorKind,
    pub now: DateTime<Utc>,
}

/// Value object bundling parameters for saving a `does_not_open` report.
pub struct UnopenableReportSaveRequest<'a> {
    pub job: &'a Job,
    pub report_input: &'a Path,
    pub output_path: &'a Path,
    pub log_path: &'a Path,
    pub note: Option<&'a str>,
    pub engine_version: &'a str,
    pub done_at: DateTime<Utc>,
    pub now: DateTime<Utc>,
}

/// `meta.json`. `kind` is the file extension, never the report type. Fields a report type does
/// not use are left out.
#[derive(Serialize, Deserialize)]
pub(crate) struct Meta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) report_type: Option<String>,
    pub(crate) engine_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) error_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) failed_at: Option<String>,
    pub(crate) kind: String,
    pub(crate) size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) year: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) target: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) done_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reported_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) note: Option<String>,
    /// The user said the file opens in Revit after the first check could not read it. Left out when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) confirmed_opens_in_revit: bool,
}

pub(crate) fn rfc3339(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}

pub(crate) fn write_meta(dir: &Path, meta: &Meta) -> io::Result<()> {
    let text = serde_json::to_vec_pretty(meta).map_err(io::Error::other)?;
    fs::write(dir.join("meta.json"), text)
}

/// Picks an unused Crockford base32 code and creates its report directory.
pub(crate) fn new_report_dir(root: &Path) -> io::Result<(String, PathBuf)> {
    for _ in 0..100 {
        let mut raw = [0u8; CODE_LEN];
        getrandom::fill(&mut raw).map_err(|e| io::Error::other(e.to_string()))?;
        let tail: String = raw
            .iter()
            .map(|b| CODE_ALPHABET[usize::from(b & 31)] as char)
            .collect();
        let code = format!("R-{tail}");
        let dir = root.join(&code);
        match fs::create_dir(&dir) {
            Ok(()) => return Ok((code, dir)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("no free report code"))
}

pub(crate) fn create_failed_report(root: &Path, req: &ReportSaveRequest<'_>) -> io::Result<String> {
    fs::create_dir_all(root)?;
    let (code, dir) = new_report_dir(root)?;
    let result = fill_failed_report(&dir, req);
    if result.is_err() {
        rollback_failed_report(&dir, req);
    }
    result.map(|()| code)
}

fn rollback_failed_report(dir: &Path, req: &ReportSaveRequest<'_>) {
    let input = dir.join(format!("input.{}", req.job.kind.ext()));
    let log = dir.join("log.jsonl");
    for (moved, back) in [(input.as_path(), req.input_path), (log.as_path(), req.log_path)] {
        if moved.exists() && !back.exists() {
            let _ = move_file(moved, back);
        }
    }
    let _ = fs::remove_dir_all(dir);
}

fn fill_failed_report(dir: &Path, req: &ReportSaveRequest<'_>) -> io::Result<()> {
    let ext = req.job.kind.ext();
    let size = fs::metadata(req.input_path)?.len();
    move_file(req.input_path, &dir.join(format!("input.{ext}")))?;
    match move_file(req.log_path, &dir.join("log.jsonl")) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let meta = Meta {
        report_type: Some(REPORT_FAILED.into()),
        engine_version: req.engine_version.to_string(),
        error_kind: Some(req.kind.as_str().to_string()),
        failed_at: Some(rfc3339(req.now)),
        kind: ext.to_string(),
        size,
        year: Some(req.job.year),
        target: Some(req.job.target),
        done_at: None,
        reported_at: None,
        note: None,
        confirmed_opens_in_revit: req.job.confirmed_opens_in_revit,
    };
    write_meta(dir, &meta)
}

pub(crate) fn create_unopenable_report(
    root: &Path,
    req: &UnopenableReportSaveRequest<'_>,
) -> io::Result<String> {
    fs::create_dir_all(root)?;
    let (code, dir) = new_report_dir(root)?;
    let ext = req.job.kind.ext();
    let input = dir.join(format!("input.{ext}"));
    let result = fill_unopenable_report(&dir, &input, ext, req);
    if result.is_err() {
        if input.is_file() && !req.report_input.exists() {
            let _ = move_file(&input, req.report_input);
        }
        let _ = fs::remove_dir_all(&dir);
    }
    result.map(|()| code)
}

fn fill_unopenable_report(
    dir: &Path,
    input: &Path,
    ext: &str,
    req: &UnopenableReportSaveRequest<'_>,
) -> io::Result<()> {
    let size = fs::metadata(req.report_input)?.len();
    // Copies come first and the original is moved last so a failed copy leaves the original in place.
    copy_if_present(req.output_path, &dir.join(format!("output.{ext}")))?;
    copy_if_present(req.log_path, &dir.join("log.jsonl"))?;
    move_file(req.report_input, input)?;
    let meta = Meta {
        report_type: Some(REPORT_DOES_NOT_OPEN.into()),
        engine_version: req.engine_version.to_string(),
        error_kind: None,
        failed_at: None,
        kind: ext.to_string(),
        size,
        year: Some(req.job.year),
        target: Some(req.job.target),
        done_at: Some(rfc3339(req.done_at)),
        reported_at: Some(rfc3339(req.now)),
        note: req.note.map(str::to_string),
        confirmed_opens_in_revit: req.job.confirmed_opens_in_revit,
    };
    write_meta(dir, &meta)
}

/// Copies `from` to `to`; a missing `from` is not an error.
pub(crate) fn copy_if_present(from: &Path, to: &Path) -> io::Result<()> {
    match fs::copy(from, to) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Renames, or copies and deletes when the two paths are on different devices.
pub(crate) fn move_file(from: &Path, to: &Path) -> io::Result<()> {
    if fs::rename(from, to).is_ok() {
        return Ok(());
    }
    if !from.exists() {
        return Err(io::ErrorKind::NotFound.into());
    }
    fs::copy(from, to)?;
    fs::remove_file(from)
}
