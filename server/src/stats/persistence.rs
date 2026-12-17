//! Atomic disk persistence, corruption protection, and keyed hashing for usage statistics.

use super::model::{
    Available, KEY_BYTES, KEY_FILE, PERSON_BYTES, STATS_FILE, StatsFile, StatsFileOut, Totals,
    VERSION,
};
use crate::jobs::rate_key;
use chrono::{DateTime, NaiveDate, Utc};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};

/// Reads (or creates) the key and the totals. An error is the reason the statistics are
/// unavailable; corrupt files on disk are left untouched.
pub(crate) fn load(dir: &Path, now: DateTime<Utc>) -> Result<Available, String> {
    fs::create_dir_all(dir).map_err(|e| format!("cannot create the directory: {e}"))?;
    cleanup_temp_files(dir);

    let stats_path = dir.join(STATS_FILE);
    let key = load_key(&dir.join(KEY_FILE), &stats_path)?;

    let totals = match fs::read(&stats_path) {
        Ok(bytes) => parse_totals(&bytes).map_err(|e| format!("{STATS_FILE} is not valid: {e}"))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(create_fresh_available(dir, key, now));
        }
        Err(e) => return Err(format!("cannot read {STATS_FILE}: {e}")),
    };
    Ok(Available {
        totals,
        key,
        dirty: false,
    })
}

fn cleanup_temp_files(dir: &Path) {
    for name in [STATS_FILE, KEY_FILE] {
        let tmp = tmp_path(&dir.join(name));
        if let Err(e) = fs::remove_file(&tmp)
            && e.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(error = ?e.kind(), "could not remove a leftover statistics temp file");
        }
    }
}

fn create_fresh_available(dir: &Path, key: [u8; KEY_BYTES], now: DateTime<Utc>) -> Available {
    let fresh = Totals {
        since: now.format("%Y-%m-%d").to_string(),
        succeeded: 0,
        failed: 0,
        contributed: 0,
        people: HashSet::new(),
        failed_files: HashMap::new(),
        fixed: 0,
        reports: HashMap::new(),
    };
    let dirty = match write_totals(dir, &fresh) {
        Ok(()) => false,
        Err(e) => {
            tracing::warn!(error = ?e.kind(), "could not write new usage statistics");
            true
        }
    };
    Available {
        totals: fresh,
        key,
        dirty,
    }
}

/// Reads the key, or makes one when the file does not exist. A key file that is there but
/// cannot be read or is not valid is never replaced: that would count everyone again.
fn load_key(path: &Path, stats_path: &Path) -> Result<[u8; KEY_BYTES], String> {
    match fs::read_to_string(path) {
        Ok(text) => {
            let hex = text.strip_suffix('\n').unwrap_or(&text);
            parse_hex::<KEY_BYTES>(hex).ok_or_else(|| {
                format!(
                    "{KEY_FILE} must hold {} lowercase hex characters",
                    KEY_BYTES * 2
                )
            })
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if stats_path.exists() {
                tracing::warn!(
                    "statistics key missing: made a new one; clients counted before may be counted again"
                );
            }
            let mut key = [0u8; KEY_BYTES];
            getrandom::fill(&mut key).map_err(|e| format!("no random source for the key: {e}"))?;
            write_atomic(path, to_hex(&key).as_bytes())
                .map_err(|e| format!("cannot write {KEY_FILE}: {e}"))?;
            Ok(key)
        }
        Err(e) => Err(format!("cannot read {KEY_FILE}: {e}")),
    }
}

fn parse_totals(bytes: &[u8]) -> Result<Totals, String> {
    let file: StatsFile = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    if file.version != VERSION {
        return Err(format!("unknown version {}", file.version));
    }
    if NaiveDate::parse_from_str(&file.since, "%Y-%m-%d").is_err() {
        return Err("since is not a YYYY-MM-DD date".into());
    }
    if let Some(bad) = file
        .people
        .iter()
        .position(|p| parse_hex::<PERSON_BYTES>(p).is_none())
    {
        return Err(format!(
            "people[{bad}] is not {} lowercase hex characters",
            PERSON_BYTES * 2
        ));
    }
    if file
        .failed_files
        .keys()
        .any(|f| parse_hex::<PERSON_BYTES>(f).is_none())
    {
        return Err(format!(
            "a key of failed_files is not {} lowercase hex characters",
            PERSON_BYTES * 2
        ));
    }
    Ok(Totals {
        since: file.since,
        succeeded: file.succeeded,
        failed: file.failed,
        contributed: file.contributed,
        people: file.people.into_iter().collect(),
        failed_files: file.failed_files,
        fixed: file.fixed,
        reports: file.reports,
    })
}

pub(crate) fn write_totals(dir: &Path, t: &Totals) -> io::Result<()> {
    let out = StatsFileOut {
        version: VERSION,
        since: &t.since,
        succeeded: t.succeeded,
        failed: t.failed,
        contributed: t.contributed,
        people: &t.people,
        failed_files: &t.failed_files,
        fixed: t.fixed,
        reports: &t.reports,
    };
    let bytes = serde_json::to_vec(&out).map_err(io::Error::other)?;
    write_atomic(&dir.join(STATS_FILE), &bytes)
}

/// Writes `<path>.tmp`, flushes it to disk and renames it over `path`, so the file on disk is
/// always either the old or the new content.
fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = tmp_path(path);
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    #[cfg(unix)]
    if let Some(parent) = path.parent()
        && let Err(e) = fs::File::open(parent).and_then(|d| d.sync_all())
    {
        tracing::debug!(error = ?e.kind(), "could not sync the statistics directory");
    }
    Ok(())
}

fn tmp_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    path.with_file_name(name)
}

/// Builds HMAC-SHA256 from a 32-byte key by zero-padding to the 64-byte block size per RFC 2104.
fn hmac_sha256(key: &[u8; KEY_BYTES]) -> Hmac<Sha256> {
    let mut padded = [0u8; 64];
    padded[..KEY_BYTES].copy_from_slice(key);
    Hmac::<Sha256>::new(&padded.into())
}

/// The stored identity of a client: the first 16 bytes of HMAC-SHA256 over its rate-limit
/// address (IPv6 grouped by /64), as hex.
pub(crate) fn person_id(key: &[u8; KEY_BYTES], ip: IpAddr) -> String {
    let mut mac = hmac_sha256(key);
    mac.update(rate_key(ip).to_string().as_bytes());
    let digest = mac.finalize().into_bytes();
    to_hex(&digest[..PERSON_BYTES])
}

/// What identifies an engine build: the hash of its program. Never fails: an engine that cannot
/// be read counts as one unknown build.
pub fn engine_build(path: &Path) -> String {
    file_id(&[0; KEY_BYTES], path).unwrap_or_else(|e| {
        tracing::warn!(error = ?e.kind(), "could not read the engine program");
        "unknown".into()
    })
}

/// The stored identity of a file: the first 16 bytes of HMAC-SHA256 over its content, as hex.
pub(crate) fn file_id(key: &[u8; KEY_BYTES], path: &Path) -> io::Result<String> {
    let mut mac = hmac_sha256(key);
    let mut file = fs::File::open(path)?;
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        match file.read(&mut buffer)? {
            0 => break,
            n => mac.update(&buffer[..n]),
        }
    }
    Ok(to_hex(&mac.finalize().into_bytes()[..PERSON_BYTES]))
}

fn to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

/// Exactly `N * 2` lowercase hex characters.
fn parse_hex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let bytes = s.as_bytes();
    if bytes.len() != N * 2 {
        return None;
    }
    let digit = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    let mut out = [0u8; N];
    for (i, o) in out.iter_mut().enumerate() {
        *o = digit(bytes[2 * i])? << 4 | digit(bytes[2 * i + 1])?;
    }
    Some(out)
}
