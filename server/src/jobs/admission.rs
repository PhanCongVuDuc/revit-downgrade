//! Admission control, rate limits, queue/disk capacity checks, and job initialization.

use super::state::Inner;
use super::types::{
    HOUR_WINDOW_MIN, Job, JobId, MAX_JOBS_PER_HOUR, MAX_QUEUED, MAX_WAITING_UPLOADS, NewJob,
    disk_use, domain_err, is_open_upload, server_full, uploads_in_progress,
};
use crate::config::MAX_BYTES;
use crate::model::{DomainError, ErrorStatus, FileKind, JobState};
use chrono::{DateTime, Duration, Utc};
use std::net::IpAddr;
use tokio_util::sync::CancellationToken;

pub(crate) fn validate_new_job(req: &NewJob, pairs: &[(u16, u16)]) -> Result<(), DomainError> {
    if req.size > MAX_BYTES {
        return Err(domain_err(
            ErrorStatus::PayloadTooLarge,
            "too_large",
            "The file is larger than 1 GiB.",
        ));
    }
    if FileKind::from_name(&req.name) != Some(req.kind) {
        return Err(domain_err(
            ErrorStatus::UnprocessableEntity,
            "bad_kind",
            "The file extension does not match the file type.",
        ));
    }
    if !pairs.contains(&(req.year, req.target)) {
        return Err(domain_err(
            ErrorStatus::UnprocessableEntity,
            "unsupported_pair",
            "This conversion is not supported.",
        ));
    }
    Ok(())
}

pub(crate) fn check_create_limits(
    g: &mut Inner,
    ip: IpAddr,
    size: u64,
    now: DateTime<Utc>,
    disk_budget: u64,
) -> Result<(), DomainError> {
    check_hourly_limit(g, ip, now)?;
    if g.jobs
        .values()
        .any(|j| j.ip == ip && matches!(j.state, JobState::Queued | JobState::Running))
    {
        return Err(domain_err(
            ErrorStatus::TooManyRequests,
            "active_job",
            "You already have a conversion in progress.",
        ));
    }
    if g.jobs.values().filter(|j| is_open_upload(j, ip)).count() >= MAX_WAITING_UPLOADS {
        return Err(uploads_in_progress());
    }
    check_queue_and_disk(g, size.saturating_mul(2), disk_budget)
}

fn check_hourly_limit(g: &mut Inner, ip: IpAddr, now: DateTime<Utc>) -> Result<(), DomainError> {
    let window = Duration::minutes(HOUR_WINDOW_MIN);
    let Some(hist) = g.history.get_mut(&ip) else {
        return Ok(());
    };
    while hist.front().is_some_and(|t| now - *t >= window) {
        hist.pop_front();
    }
    if hist.len() >= MAX_JOBS_PER_HOUR
        && let Some(&oldest) = hist.front()
    {
        let ms = (oldest + window - now).num_milliseconds().max(0) as u64;
        let secs = ms.div_ceil(1000).max(1);
        return Err(domain_err(
            ErrorStatus::TooManyRequests,
            "hourly_limit",
            "Hourly limit reached. Try again later.",
        )
        .retry_after(secs));
    }
    Ok(())
}

pub(crate) fn check_confirm_state(g: &Inner, id: &JobId) -> Result<(IpAddr, u64), DomainError> {
    let Some(j) = g.jobs.get(id) else {
        return Err(domain_err(
            ErrorStatus::NotFound,
            "not_found",
            "Job not found.",
        ));
    };
    match j.state {
        JobState::NeedsCheck => Ok((j.ip, j.size)),
        JobState::Expired => Err(domain_err(
            ErrorStatus::Gone,
            "expired",
            "This job has expired.",
        )),
        _ => Err(domain_err(
            ErrorStatus::Conflict,
            "not_needs_check",
            "This conversion is not waiting for a check.",
        )),
    }
}

pub(crate) fn check_confirm_limits(
    g: &Inner,
    ip: IpAddr,
    size: u64,
    disk_budget: u64,
) -> Result<(), DomainError> {
    if g.jobs
        .values()
        .any(|j| j.ip == ip && matches!(j.state, JobState::Queued | JobState::Running))
    {
        return Err(domain_err(
            ErrorStatus::TooManyRequests,
            "active_job",
            "You already have a conversion in progress.",
        ));
    }
    // The input is already held; the output still needs room.
    check_queue_and_disk(g, size, disk_budget)
}

fn check_queue_and_disk(g: &Inner, needed_bytes: u64, disk_budget: u64) -> Result<(), DomainError> {
    if g.jobs
        .values()
        .filter(|j| j.state == JobState::Queued)
        .count()
        >= MAX_QUEUED
    {
        return Err(domain_err(
            ErrorStatus::ServiceUnavailable,
            "queue_full",
            "The queue is full. Try again shortly.",
        )
        .retry_after(60));
    }
    let in_use: u64 = g.jobs.values().map(disk_use).sum();
    if in_use.saturating_add(needed_bytes) > disk_budget {
        return Err(server_full());
    }
    Ok(())
}

pub(crate) fn build_job(id: JobId, req: NewJob, ip: IpAddr, now: DateTime<Utc>, seq: u64) -> Job {
    Job {
        id,
        name: req.name,
        size: req.size,
        kind: req.kind,
        year: req.year,
        target: req.target,
        ip,
        state: JobState::WaitingUpload,
        created_at: now,
        started_at: None,
        finished_at: None,
        expires_at: None,
        error: None,
        dropped: Vec::new(),
        received: 0,
        last_activity: now,
        output_size: 0,
        cancel: CancellationToken::new(),
        report_code: None,
        report_owned: false,
        report_deleted: false,
        already_reported: false,
        file_id: None,
        reporting: false,
        open_report: None,
        incomplete: false,
        confirmed_opens_in_revit: false,
        seq,
    }
}
