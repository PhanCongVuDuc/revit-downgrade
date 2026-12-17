import { ApiError, createJob, deleteJob, getJob, type JobStatus, type ServerInfo, uploadFile } from '@/api';
import { isUploadLockHeld } from '@/shared/locks/uploadLock';
import { readRevitFileInfo, RevitFileError, type RevitFileInfo } from '@/shared/revit-file/readRevitFileInfo';

import type { PollingFlow } from './convertPollingFlow';
import type { ConvertStateContext } from './convertState';
import type { UploadEntry } from './uploadRegistry';

type UploadPolling = Pick<PollingFlow, 'poll' | 'apply'>;

/** Checks whether an earlier incomplete upload for the same file can be continued. */
async function checkEarlierUpload(ctx: ConvertStateContext, entry: UploadEntry): Promise<JobStatus | 'busy' | 'new'> {
  let current: JobStatus;
  try {
    current = await getJob(entry.jobId);
  } catch (cause) {
    if (cause instanceof ApiError && (cause.status === 404 || cause.status === 410)) {
      ctx.rt.uploads.remove(entry.jobId);
    }
    return 'new';
  }
  if (current.state !== 'waiting_upload') {
    ctx.rt.uploads.remove(entry.jobId);
    return 'new';
  }
  return (await isUploadLockHeld(entry.jobId)) ? 'busy' : current;
}

function applyAllowedTargets(ctx: ConvertStateContext, server: ServerInfo, read: RevitFileInfo): void {
  const allowed = [...new Set(server.pairs.filter(([from]) => from === read.year).map(([, to]) => to))];
  allowed.sort((a, b) => b - a);
  const highest = allowed[0];
  if (highest === undefined) {
    ctx.fail('unsupported_year');
    return;
  }
  ctx.refs.targets.value = allowed;
  ctx.refs.target.value = allowed.includes(read.year - 1) ? read.year - 1 : highest;
  ctx.refs.phase.value = 'ready';
}

function findAbandonedUploadId(ctx: ConvertStateContext): string | null {
  const { refs } = ctx;
  const failedId = refs.phase.value === 'error' && refs.error.value?.code === 'upload_failed' ? refs.jobId.value : null;
  return failedId && refs.ownsJob.value && ctx.holdsLock(failedId) ? failedId : null;
}

async function resolveEarlierChoice(ctx: ConvertStateContext, earlier: UploadEntry, token: number): Promise<boolean> {
  const outcome = await checkEarlierUpload(ctx, earlier);
  if (token !== ctx.rt.session) {
    return true;
  }
  if (outcome === 'busy') {
    ctx.fail('upload_in_other_tab');
    return true;
  }
  if (outcome !== 'new') {
    ctx.refs.targets.value = [outcome.target];
    ctx.refs.target.value = outcome.target;
    ctx.rt.pendingContinue = { jobId: earlier.jobId, uploadUrl: earlier.uploadUrl };
    ctx.refs.continuing.value = true;
    ctx.refs.phase.value = 'ready';
    return true;
  }
  return false;
}

async function handleUploadFailure(
  ctx: ConvertStateContext,
  polling: UploadPolling,
  id: string | null,
  cause: unknown,
  token: number,
): Promise<void> {
  ctx.rt.uploadAbort = null;
  let current: JobStatus | null = null;
  if (id) {
    try {
      current = await getJob(id);
    } catch {
      current = null;
    }
  }
  if (token !== ctx.rt.session) {
    return;
  }
  if (id && current && current.state !== 'waiting_upload') {
    ctx.unlock();
    if (ctx.refs.continuing.value) {
      ctx.refs.ownsJob.value = false;
    }
    await polling.apply(id, current, token);
    return;
  }
  if (cause instanceof ApiError && cause.code === 'job_gone' && id) {
    ctx.unlock();
    ctx.rt.uploads.remove(id);
  }
  ctx.failFrom(cause);
}

function shouldDeleteOnCancel(ctx: ConvertStateContext, id: string | null): boolean {
  if (id === null) {
    return false;
  }
  const { phase, error, ownsJob } = ctx.refs;
  if (phase.value === 'needs_check') {
    return true;
  }
  if (!ownsJob.value) {
    return false;
  }
  const uploadingHere = phase.value === 'uploading' || (phase.value === 'error' && error.value?.code === 'upload_failed');
  const pastUpload = phase.value === 'queued' || phase.value === 'running';
  return (uploadingHere && ctx.holdsLock(id)) || (pastUpload && ctx.rt.uploadedThisSession);
}

async function runTusUpload(
  ctx: ConvertStateContext,
  polling: UploadPolling,
  token: number,
  chosen: File,
  url: string,
): Promise<void> {
  ctx.refs.phase.value = 'uploading';
  ctx.refs.error.value = null;
  const controller = new AbortController();
  ctx.rt.uploadAbort = controller;
  const id = ctx.refs.jobId.value;
  try {
    await uploadFile(chosen, url, {
      signal: controller.signal,
      onProgress: (sent, total) => {
        if (token === ctx.rt.session) {
          ctx.refs.progress.value = total > 0 ? sent / total : 0;
        }
      },
    });
  } catch (cause) {
    if (token === ctx.rt.session) {
      await handleUploadFailure(ctx, polling, id, cause, token);
    }
    return;
  }
  if (token !== ctx.rt.session) {
    return;
  }
  ctx.rt.uploadAbort = null;
  ctx.unlock();
  if (id) {
    ctx.rt.uploads.remove(id);
  }
  ctx.rt.uploadedThisSession = true;
  ctx.refs.progress.value = 1;
  ctx.refs.phase.value = 'queued';
  await polling.poll(token);
}

async function chooseRevitFile(ctx: ConvertStateContext, chosen: File): Promise<void> {
  const phase = ctx.refs.phase.value;
  if (phase !== 'pick' && phase !== 'ready' && phase !== 'error') {
    return;
  }
  const abandoned = findAbandonedUploadId(ctx);
  ctx.stop();
  const token = ctx.rt.session;
  ctx.clearAll();
  ctx.refs.file.value = chosen;
  if (abandoned) {
    ctx.rt.uploads.remove(abandoned);
    void deleteJob(abandoned).catch(() => undefined);
  }
  let read: RevitFileInfo;
  try {
    read = await readRevitFileInfo(chosen);
  } catch (cause) {
    if (token === ctx.rt.session) {
      ctx.fail(cause instanceof RevitFileError ? cause.code : 'unreadable');
    }
    return;
  }
  const server = await ctx.load();
  if (token !== ctx.rt.session || !server) {
    return;
  }
  ctx.refs.info.value = read;
  const earlier = ctx.rt.uploads.find(chosen);
  if (earlier && (await resolveEarlierChoice(ctx, earlier, token))) {
    return;
  }
  applyAllowedTargets(ctx, server, read);
}

async function submitConversion(ctx: ConvertStateContext, polling: UploadPolling): Promise<void> {
  const chosen = ctx.refs.file.value;
  const read = ctx.refs.info.value;
  const year = ctx.refs.target.value;
  if (ctx.refs.phase.value !== 'ready' || !chosen || !read || year === null) {
    return;
  }
  ctx.stop();
  const token = ctx.rt.session;
  const earlier = ctx.rt.pendingContinue;
  if (earlier) {
    ctx.rt.pendingContinue = null;
    if (!(await ctx.lock(earlier.jobId))) {
      if (token === ctx.rt.session) {
        ctx.refs.continuing.value = false;
        ctx.fail('upload_in_other_tab');
      }
      return;
    }
    if (token !== ctx.rt.session) {
      return;
    }
    ctx.refs.jobId.value = earlier.jobId;
    ctx.rt.uploadUrl = earlier.uploadUrl;
    ctx.refs.ownsJob.value = true;
    await runTusUpload(ctx, polling, token, chosen, earlier.uploadUrl);
    return;
  }
  ctx.refs.phase.value = 'uploading';
  ctx.refs.progress.value = 0;
  ctx.refs.error.value = null;
  let created: { jobId: string; uploadUrl: string };
  try {
    created = await createJob({ name: chosen.name, size: chosen.size, kind: read.kind, year: read.year, target: year });
  } catch (cause) {
    if (token === ctx.rt.session) {
      ctx.failFrom(cause);
    }
    return;
  }
  if (token !== ctx.rt.session) {
    await deleteJob(created.jobId).catch(() => undefined);
    return;
  }
  ctx.refs.jobId.value = created.jobId;
  ctx.rt.uploadUrl = created.uploadUrl;
  ctx.refs.ownsJob.value = true;
  ctx.rt.uploads.add(chosen, created.jobId, created.uploadUrl);
  await ctx.lock(created.jobId);
  if (token === ctx.rt.session) {
    await runTusUpload(ctx, polling, token, chosen, created.uploadUrl);
  }
}

async function retryFailedUpload(ctx: ConvertStateContext, polling: UploadPolling): Promise<void> {
  const chosen = ctx.refs.file.value;
  const url = ctx.rt.uploadUrl;
  const id = ctx.refs.jobId.value;
  const canRetry =
    ctx.refs.phase.value === 'error' &&
    ctx.refs.error.value?.code === 'upload_failed' &&
    chosen !== null &&
    id !== null &&
    url !== null &&
    ctx.holdsLock(id);
  if (!canRetry) {
    return;
  }
  ctx.stop();
  await runTusUpload(ctx, polling, ctx.rt.session, chosen, url);
}

async function cancelConversion(ctx: ConvertStateContext): Promise<void> {
  const id = ctx.refs.jobId.value;
  const mayDelete = shouldDeleteOnCancel(ctx, id);
  ctx.stop();
  ctx.clearAll();
  if (id && mayDelete) {
    ctx.rt.uploads.remove(id);
    await deleteJob(id).catch(() => undefined);
  }
}

export function createUploadFlow(ctx: ConvertStateContext, polling: UploadPolling) {
  return {
    chooseFile: (chosen: File) => chooseRevitFile(ctx, chosen),
    setTarget: (year: number) => {
      if (ctx.refs.phase.value === 'ready' && ctx.refs.targets.value.includes(year)) {
        ctx.refs.target.value = year;
      }
    },
    submit: () => submitConversion(ctx, polling),
    retryUpload: () => retryFailedUpload(ctx, polling),
    cancel: () => cancelConversion(ctx),
  };
}
