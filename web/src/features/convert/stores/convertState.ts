import { computed, ref, shallowRef } from 'vue';

import { ApiError, type DroppedElement, getInfo, jobFileUrl, type JobStatus, type ServerInfo } from '@/api';
import { acquireUploadLock } from '@/shared/locks/uploadLock';
import type { RevitFileInfo } from '@/shared/revit-file/readRevitFileInfo';
import { safeStorage } from '@/shared/storage/safeStorage';

import { downloadedJobRegistry } from './downloadedJobs';
import { keptReportRegistry } from './keptReports';
import { uploadRegistry } from './uploadRegistry';

/**
 * `needs_check`: the server could not read the file, so it asks the user to check it before converting it anyway.
 */
export type ConvertPhase =
  | 'pick'
  | 'ready'
  | 'uploading'
  | 'queued'
  | 'running'
  | 'needs_check'
  | 'done'
  | 'failed'
  | 'error';

/**
 * What went wrong. In phase `error`: a reader code (`bad_extension`, `too_large`, `not_ole`, `not_revit`, `unreadable`),
 * `unsupported_year`, `server_restarted`, `expired`, `cancelled`, `upload_in_other_tab`, or an API code (`hourly_limit`,
 * `upload_failed`, `job_gone`, `network`, ...). In phase `failed`: the job's error kind (`refused`, `corrupt`, ...).
 */
export interface ConvertError {
  code: string;
  message: string | null;
  retryAfterS: number | null;
}

export const POLL_INTERVAL_MS = 2000;
export const JOB_ID = /^[0-9a-f]{32}$/;

/**
 * A request to delete a failed job's report: `gone` means the job is no longer on the server, so only the author can
 * delete the file; `failed` that the server could not, or could not be reached.
 */
export type ReportDeletion = 'idle' | 'deleting' | 'gone' | 'failed';

function createReactiveState() {
  const phase = ref<ConvertPhase>('pick');
  const file = shallowRef<File | null>(null);
  const info = ref<RevitFileInfo | null>(null);
  const target = ref<number | null>(null);
  const targets = ref<number[]>([]);
  const progress = ref(0);
  const position = ref<number | null>(null);
  const elapsedS = ref(0);
  const estimateS = ref(0);
  const expiresAt = ref<string | null>(null);
  const dropped = ref<DroppedElement[] | null>(null);
  const error = ref<ConvertError | null>(null);
  const reportCode = ref<string | null>(null);
  const reportOwned = ref(false);
  const reportDeleted = ref(false);
  const reportDeletion = ref<ReportDeletion>('idle');
  const alreadyReported = ref(false);
  const incomplete = ref(false);
  const confirming = ref(false);
  const jobSize = ref<number | null>(null);
  const unopenableSending = ref(false);
  const unopenableProgress = ref(0);
  const unopenableError = ref<string | null>(null);
  const jobId = ref<string | null>(null);
  const droppedError = ref<string | null>(null);
  const result = ref<JobStatus['result']>(null);
  const downloaded = ref(false);
  const continuing = ref(false);
  const ownsJob = ref(false);
  const downloadUrl = computed(() => (jobId.value !== null && result.value !== null ? jobFileUrl(jobId.value) : null));
  const canReuseFile = computed(
    () => file.value !== null && jobSize.value !== null && file.value.size === jobSize.value,
  );

  return {
    phase,
    file,
    info,
    target,
    targets,
    progress,
    position,
    elapsedS,
    estimateS,
    expiresAt,
    dropped,
    error,
    reportCode,
    reportOwned,
    reportDeleted,
    reportDeletion,
    alreadyReported,
    incomplete,
    confirming,
    jobSize,
    unopenableSending,
    unopenableProgress,
    unopenableError,
    jobId,
    droppedError,
    result,
    downloaded,
    continuing,
    ownsJob,
    downloadUrl,
    canReuseFile,
  };
}

function createRuntimeState() {
  const uploads = uploadRegistry(safeStorage());
  uploads.prune();
  return {
    serverInfo: null as ServerInfo | null,
    loading: null as Promise<ServerInfo> | null,
    session: 0,
    pollTimer: null as ReturnType<typeof setTimeout> | null,
    expiryTimer: null as ReturnType<typeof setTimeout> | null,
    expiryScheduledFor: null as string | null,
    uploadAbort: null as AbortController | null,
    reportAbort: null as AbortController | null,
    uploadedThisSession: false,
    uploadUrl: null as string | null,
    pendingContinue: null as { jobId: string; uploadUrl: string } | null,
    lockedJob: null as string | null,
    releaseLock: null as (() => void) | null,
    uploads,
    keptReports: keptReportRegistry(safeStorage()),
    downloadedJobs: downloadedJobRegistry(safeStorage()),
  };
}

export type ConvertRefs = ReturnType<typeof createReactiveState>;
export type ConvertRuntime = ReturnType<typeof createRuntimeState>;

export function codeOf(cause: unknown): string {
  return cause instanceof ApiError ? cause.code : 'network';
}

function createLockControls(rt: ConvertRuntime) {
  function holdsLock(id: string): boolean {
    return rt.lockedJob === id;
  }

  function unlock(): void {
    rt.releaseLock?.();
    rt.releaseLock = null;
    rt.lockedJob = null;
  }

  async function lock(id: string): Promise<boolean> {
    if (holdsLock(id)) {
      return true;
    }
    unlock();
    const release = await acquireUploadLock(id);
    if (!release) {
      return false;
    }
    rt.lockedJob = id;
    rt.releaseLock = release;
    return true;
  }

  return { holdsLock, lock, unlock };
}

function resetJobRefs(refs: ConvertRefs, rt: ConvertRuntime, unlock: () => void): void {
  refs.progress.value = 0;
  refs.position.value = null;
  refs.elapsedS.value = 0;
  refs.estimateS.value = 0;
  refs.expiresAt.value = null;
  refs.dropped.value = null;
  refs.error.value = null;
  refs.reportCode.value = null;
  refs.reportOwned.value = false;
  refs.reportDeleted.value = false;
  refs.reportDeletion.value = 'idle';
  refs.alreadyReported.value = false;
  refs.incomplete.value = false;
  refs.confirming.value = false;
  refs.jobSize.value = null;
  refs.unopenableSending.value = false;
  refs.unopenableProgress.value = 0;
  refs.unopenableError.value = null;
  refs.droppedError.value = null;
  refs.result.value = null;
  refs.downloaded.value = false;
  refs.jobId.value = null;
  rt.uploadUrl = null;
  refs.continuing.value = false;
  refs.ownsJob.value = false;
  rt.pendingContinue = null;
  rt.expiryScheduledFor = null;
  unlock();
}

function stopSession(refs: ConvertRefs, rt: ConvertRuntime): void {
  rt.session += 1;
  if (rt.pollTimer !== null) {
    clearTimeout(rt.pollTimer);
    rt.pollTimer = null;
  }
  if (rt.expiryTimer !== null) {
    clearTimeout(rt.expiryTimer);
    rt.expiryTimer = null;
  }
  rt.expiryScheduledFor = null;
  rt.uploadAbort?.abort();
  rt.uploadAbort = null;
  rt.reportAbort?.abort();
  rt.reportAbort = null;
  refs.unopenableSending.value = false;
  rt.uploadedThisSession = false;
}

export function createConvertState() {
  const refs = createReactiveState();
  const rt = createRuntimeState();
  const locks = createLockControls(rt);

  function fail(code: string, message: string | null = null, retryAfterS: number | null = null): void {
    refs.error.value = { code, message, retryAfterS };
    refs.phase.value = 'error';
  }

  function failFrom(cause: unknown): void {
    if (cause instanceof ApiError) {
      fail(cause.code, cause.message, cause.retryAfterS);
    } else {
      fail('unknown', cause instanceof Error ? cause.message : String(cause));
    }
  }

  function clearJob(): void {
    resetJobRefs(refs, rt, locks.unlock);
  }

  function clearAll(): void {
    clearJob();
    refs.file.value = null;
    refs.info.value = null;
    refs.target.value = null;
    refs.targets.value = [];
    refs.phase.value = 'pick';
  }

  async function load(): Promise<ServerInfo | null> {
    if (rt.serverInfo) {
      return rt.serverInfo;
    }
    rt.loading ??= getInfo().finally(() => {
      rt.loading = null;
    });
    try {
      rt.serverInfo = await rt.loading;
      return rt.serverInfo;
    } catch (cause) {
      failFrom(cause);
      return null;
    }
  }

  return {
    refs,
    rt,
    ...locks,
    fail,
    failFrom,
    stop: () => {
      stopSession(refs, rt);
    },
    clearJob,
    clearAll,
    load,
  };
}

export type ConvertStateContext = ReturnType<typeof createConvertState>;
