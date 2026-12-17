import { ApiError, confirmJob, getDropped, getJob, type JobStatus } from '@/api';

import { codeOf, type ConvertStateContext, JOB_ID, POLL_INTERVAL_MS } from './convertState';

/** Displays a retained failure report when the underlying job record is no longer on the server. */
function showKeptReport(ctx: ConvertStateContext, code: string): void {
  ctx.refs.reportCode.value = code;
  ctx.refs.reportOwned.value = true;
  ctx.refs.reportDeletion.value = 'gone';
  ctx.refs.error.value = { code: 'failed', message: null, retryAfterS: null };
  ctx.refs.phase.value = 'failed';
}

function applyJobMetadata(ctx: ConvertStateContext, id: string, current: JobStatus): void {
  const { refs, rt } = ctx;
  refs.info.value ??= { kind: current.kind, year: current.year };
  refs.target.value ??= current.target;
  refs.position.value = current.position;
  refs.elapsedS.value = current.elapsedS;
  refs.estimateS.value = current.estimateS;
  refs.expiresAt.value = current.expiresAt;
  refs.reportCode.value = current.reportCode;
  refs.reportOwned.value = current.reportOwned;
  refs.reportDeleted.value = current.reportDeleted;
  refs.alreadyReported.value = current.alreadyReported;
  refs.incomplete.value = current.incomplete;
  if (current.reportDeleted) {
    rt.keptReports.remove(id);
  } else if (current.state === 'failed' && current.reportOwned && current.reportCode !== null) {
    rt.keptReports.add(id, current.reportCode);
  }
  refs.jobSize.value = current.size;
  refs.result.value = current.result;
  if (current.state !== 'waiting_upload') {
    rt.uploads.remove(id);
  }
}

async function loadDroppedElements(
  ctx: ConvertStateContext,
  id: string,
  current: JobStatus,
  token: number,
): Promise<void> {
  if (current.result?.droppedCount === 0) {
    ctx.refs.dropped.value = [];
    return;
  }
  try {
    const list = await getDropped(id);
    if (token === ctx.rt.session) {
      ctx.refs.dropped.value = list;
      ctx.refs.droppedError.value = null;
    }
  } catch (cause) {
    if (token === ctx.rt.session) {
      ctx.refs.droppedError.value = codeOf(cause);
    }
  }
}

function schedulePollTimer(ctx: ConvertStateContext, token: number): void {
  ctx.rt.pollTimer = setTimeout(() => {
    ctx.rt.pollTimer = null;
    void pollJob(ctx, token);
  }, POLL_INTERVAL_MS);
}

function scheduleExpiryTimer(ctx: ConvertStateContext, token: number, at: string | null): void {
  const when = at === null ? Number.NaN : Date.parse(at);
  if (Number.isNaN(when) || at === ctx.rt.expiryScheduledFor) {
    return;
  }
  ctx.rt.expiryScheduledFor = at;
  if (ctx.rt.expiryTimer !== null) {
    clearTimeout(ctx.rt.expiryTimer);
  }
  const delay = Math.min(Math.max(0, when - Date.now()) + 1000, 2 ** 31 - 1);
  ctx.rt.expiryTimer = setTimeout(() => {
    ctx.rt.expiryTimer = null;
    if (token === ctx.rt.session) {
      void pollJob(ctx, token);
    }
  }, delay);
}

function handlePollError(ctx: ConvertStateContext, id: string, cause: unknown, token: number): void {
  if (cause instanceof ApiError && (cause.status === 404 || cause.status === 410)) {
    ctx.rt.uploads.remove(id);
    const kept = ctx.rt.keptReports.find(id);
    if (kept !== null) {
      showKeptReport(ctx, kept);
    } else {
      ctx.fail(cause.status === 404 ? 'server_restarted' : 'expired');
    }
    return;
  }
  const retryableStatus =
    cause instanceof ApiError && (cause.status === 0 || cause.status === 429 || cause.status >= 500);
  const activePhase = ctx.refs.phase.value === 'queued' || ctx.refs.phase.value === 'running';
  if (retryableStatus && activePhase) {
    schedulePollTimer(ctx, token);
  } else {
    ctx.failFrom(cause);
  }
}

async function applyJobState(ctx: ConvertStateContext, id: string, current: JobStatus, token: number): Promise<void> {
  applyJobMetadata(ctx, id, current);
  switch (current.state) {
    case 'waiting_upload':
      if (ctx.rt.uploadedThisSession) {
        ctx.refs.phase.value = 'queued';
        schedulePollTimer(ctx, token);
      } else {
        ctx.clearAll();
      }
      return;
    case 'queued':
    case 'running':
      ctx.refs.phase.value = current.state;
      schedulePollTimer(ctx, token);
      return;
    case 'needs_check':
      ctx.refs.phase.value = 'needs_check';
      return;
    case 'done':
      ctx.refs.phase.value = 'done';
      scheduleExpiryTimer(ctx, token, current.expiresAt);
      await loadDroppedElements(ctx, id, current, token);
      return;
    case 'failed':
      ctx.refs.error.value = {
        code: current.error?.kind ?? 'failed',
        message: current.error?.message ?? null,
        retryAfterS: null,
      };
      ctx.refs.phase.value = 'failed';
      return;
    case 'cancelled':
      ctx.refs.jobId.value = null;
      ctx.fail('cancelled');
      return;
    case 'expired':
      ctx.fail('expired');
      return;
  }
}

async function pollJob(ctx: ConvertStateContext, token: number): Promise<void> {
  const id = ctx.refs.jobId.value;
  if (!id) {
    return;
  }
  try {
    const current = await getJob(id);
    if (token === ctx.rt.session) {
      await applyJobState(ctx, id, current, token);
    }
  } catch (cause) {
    if (token === ctx.rt.session) {
      handlePollError(ctx, id, cause, token);
    }
  }
}

async function confirmJobOpens(ctx: ConvertStateContext): Promise<void> {
  const id = ctx.refs.jobId.value;
  if (ctx.refs.phase.value !== 'needs_check' || !id || ctx.refs.confirming.value) {
    return;
  }
  const token = ctx.rt.session;
  ctx.refs.confirming.value = true;
  try {
    await confirmJob(id);
  } catch (cause) {
    if (token !== ctx.rt.session) {
      return;
    }
    ctx.refs.confirming.value = false;
    if (cause instanceof ApiError && (cause.status === 404 || cause.status === 410)) {
      ctx.fail(cause.status === 404 ? 'server_restarted' : 'expired');
    } else if (cause instanceof ApiError && cause.code === 'not_needs_check') {
      await pollJob(ctx, token);
    } else {
      ctx.failFrom(cause);
    }
    return;
  }
  if (token !== ctx.rt.session) {
    return;
  }
  ctx.refs.confirming.value = false;
  ctx.refs.incomplete.value = false;
  ctx.refs.phase.value = 'queued';
  await pollJob(ctx, token);
}

async function resumeJob(ctx: ConvertStateContext, id?: string): Promise<boolean> {
  if (!id || !JOB_ID.test(id)) {
    return false;
  }
  ctx.stop();
  const token = ctx.rt.session;
  ctx.clearAll();
  ctx.refs.jobId.value = id;
  ctx.refs.downloaded.value = ctx.rt.downloadedJobs.has(id);
  await pollJob(ctx, token);
  return true;
}

export function createPollingFlow(ctx: ConvertStateContext) {
  return {
    poll: (token: number) => pollJob(ctx, token),
    apply: (id: string, current: JobStatus, token: number) => applyJobState(ctx, id, current, token),
    confirmOpens: () => confirmJobOpens(ctx),
    resume: (id?: string) => resumeJob(ctx, id),
  };
}

export type PollingFlow = ReturnType<typeof createPollingFlow>;
