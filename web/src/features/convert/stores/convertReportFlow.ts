import { ApiError, deleteJob, deleteJobReport, finishOpenReport, getJob, startOpenReport, uploadFile } from '@/api';

import { codeOf, type ConvertStateContext } from './convertState';

async function lookupExistingReportCode(ctx: ConvertStateContext, id: string, token: number): Promise<boolean> {
  try {
    const current = await getJob(id);
    if (current.reportCode === null) {
      return false;
    }
    if (token === ctx.rt.session) {
      ctx.refs.reportCode.value = current.reportCode;
    }
    return true;
  } catch {
    return false;
  }
}

/** Resolves the error code shown when an unopenable-file report fails. */
async function reportFailureCode(
  ctx: ConvertStateContext,
  id: string,
  cause: unknown,
  token: number,
): Promise<string> {
  const code = codeOf(cause);
  if (code === 'upload_closed' || code === 'already_reported') {
    return (await lookupExistingReportCode(ctx, id, token)) ? 'already_reported' : code;
  }
  if (code !== 'job_gone') {
    return code;
  }
  try {
    await getJob(id);
    return 'upload_failed';
  } catch (again) {
    return again instanceof ApiError && again.status === 410 ? 'expired' : codeOf(again);
  }
}

async function deleteJobNow(ctx: ConvertStateContext): Promise<void> {
  const id = ctx.refs.jobId.value;
  if (!id) {
    return;
  }
  ctx.stop();
  const token = ctx.rt.session;
  try {
    await deleteJob(id);
  } catch (cause) {
    const gone = cause instanceof ApiError && (cause.status === 404 || cause.status === 410);
    if (!gone) {
      if (token === ctx.rt.session) {
        ctx.failFrom(cause);
      }
      return;
    }
  }
  if (token === ctx.rt.session) {
    ctx.rt.uploads.remove(id);
    ctx.rt.downloadedJobs.remove(id);
    ctx.clearAll();
  }
}

async function deleteFailedReport(ctx: ConvertStateContext): Promise<void> {
  const id = ctx.refs.jobId.value;
  const { phase, reportOwned, reportDeleted, reportDeletion } = ctx.refs;
  if (phase.value !== 'failed' || !id || !reportOwned.value || reportDeleted.value || reportDeletion.value === 'deleting') {
    return;
  }
  const token = ctx.rt.session;
  reportDeletion.value = 'deleting';
  try {
    await deleteJobReport(id);
    ctx.rt.keptReports.remove(id);
    if (token === ctx.rt.session) {
      reportDeleted.value = true;
      reportDeletion.value = 'idle';
    }
  } catch (cause) {
    if (token === ctx.rt.session) {
      const gone = cause instanceof ApiError && (cause.status === 404 || cause.status === 410);
      reportDeletion.value = gone ? 'gone' : 'failed';
    }
  }
}

async function sendUnopenableReport(ctx: ConvertStateContext, note: string, picked?: File): Promise<boolean> {
  const { refs, rt } = ctx;
  const id = refs.jobId.value;
  if (refs.phase.value !== 'done' || !id || refs.reportCode.value !== null || refs.unopenableSending.value) {
    return false;
  }
  const chosen = picked ?? (refs.canReuseFile.value ? refs.file.value : null);
  if (!chosen) {
    refs.unopenableError.value = 'needs_file';
    return false;
  }
  const token = rt.session;
  const controller = new AbortController();
  rt.reportAbort = controller;
  refs.unopenableSending.value = true;
  refs.unopenableProgress.value = 0;
  refs.unopenableError.value = null;
  const trimmed = note.trim();
  try {
    const url = await startOpenReport(id, chosen.size, trimmed === '' ? undefined : trimmed);
    await uploadFile(chosen, url, {
      signal: controller.signal,
      onProgress: (sent, total) => {
        if (token === rt.session) {
          refs.unopenableProgress.value = total > 0 ? sent / total : 0;
        }
      },
    });
    const code = await finishOpenReport(id);
    if (token === rt.session) {
      refs.reportCode.value = code;
    }
    return true;
  } catch (cause) {
    if (token === rt.session) {
      const failure = await reportFailureCode(ctx, id, cause, token);
      if (token === rt.session) {
        refs.unopenableError.value = failure;
      }
    }
    return false;
  } finally {
    if (token === rt.session) {
      rt.reportAbort = null;
      refs.unopenableSending.value = false;
    }
  }
}

export function createReportFlow(ctx: ConvertStateContext) {
  return {
    deleteNow: () => deleteJobNow(ctx),
    deleteReport: () => deleteFailedReport(ctx),
    reportUnopenable: (note: string, picked?: File) => sendUnopenableReport(ctx, note, picked),
    markDownloaded: () => {
      const id = ctx.refs.jobId.value;
      if (!id) {
        return;
      }
      ctx.rt.downloadedJobs.add(id);
      ctx.refs.downloaded.value = true;
    },
  };
}
