//! Desktop report commit and constant-time bearer delete-token verification.

use super::storage::{
    Meta, REPORT_DOES_NOT_OPEN, move_file, new_report_dir, rfc3339, write_meta,
};
use chrono::{DateTime, Utc};
use std::fs;
use std::io;
use std::path::Path;

const DELETE_TOKEN_HASH_FILE: &str = "delete_token.sha256";

/// Value object holding metadata and file paths for committing a desktop report.
pub struct DesktopReportSaveRequest<'a> {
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

/// Alias preserved for callers referencing desktop report input specifications.
pub type DesktopReportInput<'a> = DesktopReportSaveRequest<'a>;

/// Result of attempting to delete a desktop report with a bearer delete token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteByTokenOutcome {
    Deleted,
    NotFound,
    Forbidden,
}

pub(crate) fn commit_desktop(
    root: &Path,
    spec: &DesktopReportSaveRequest<'_>,
    now: DateTime<Utc>,
) -> io::Result<String> {
    fs::create_dir_all(root)?;
    let (code, dir) = new_report_dir(root)?;
    let result = fill_desktop_report(&dir, spec, now);
    if result.is_err() {
        let _ = fs::remove_dir_all(&dir);
    }
    result.map(|()| code)
}

fn fill_desktop_report(
    dir: &Path,
    spec: &DesktopReportSaveRequest<'_>,
    now: DateTime<Utc>,
) -> io::Result<()> {
    let ext = spec.kind_ext;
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
        error_kind: (!is_dno)
            .then(|| spec.error_kind.map(str::to_string))
            .flatten(),
        failed_at: (!is_dno).then(|| ts.clone()),
        kind: ext.to_string(),
        size,
        year: spec.year,
        target: spec.target,
        done_at: None,
        reported_at: is_dno.then_some(ts),
        note: spec.note.map(str::to_string),
        confirmed_opens_in_revit: false,
    };
    write_meta(dir, &meta)?;
    fs::write(dir.join(DELETE_TOKEN_HASH_FILE), spec.delete_token_sha256)
}

pub(crate) fn remove_with_token(
    root: &Path,
    code: &str,
    provided_sha256_hex: &str,
) -> io::Result<DeleteByTokenOutcome> {
    if code.is_empty() || code.contains('/') || code.contains('\\') || code.contains("..") {
        return Ok(DeleteByTokenOutcome::NotFound);
    }
    let dir = root.join(code);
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
    match fs::remove_dir_all(&dir) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(DeleteByTokenOutcome::Deleted),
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
