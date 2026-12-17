import { defineStore } from 'pinia';
import { watch } from 'vue';

import { createPollingFlow } from './convertPollingFlow';
import { createReportFlow } from './convertReportFlow';
import {
  createConvertState,
  POLL_INTERVAL_MS,
  type ConvertError,
  type ConvertPhase,
  type ReportDeletion,
} from './convertState';
import { createUploadFlow } from './convertUploadFlow';

export { POLL_INTERVAL_MS, type ConvertError, type ConvertPhase, type ReportDeletion };

function onBeforeUnload(event: BeforeUnloadEvent): void {
  event.preventDefault();
}

export const useConvertStore = defineStore('convert', () => {
  const state = createConvertState();
  const polling = createPollingFlow(state);
  const upload = createUploadFlow(state, polling);
  const reports = createReportFlow(state);

  watch(
    state.refs.phase,
    (now, before) => {
      if (now === 'uploading') {
        window.addEventListener('beforeunload', onBeforeUnload);
      } else if (before === 'uploading') {
        window.removeEventListener('beforeunload', onBeforeUnload);
      }
    },
    { flush: 'sync' },
  );

  function $reset(): void {
    state.stop();
    state.clearAll();
    state.rt.serverInfo = null;
    state.rt.loading = null;
  }

  return {
    ...state.refs,
    load: state.load,
    chooseFile: upload.chooseFile,
    setTarget: upload.setTarget,
    submit: upload.submit,
    retryUpload: upload.retryUpload,
    cancel: upload.cancel,
    confirmOpens: polling.confirmOpens,
    deleteNow: reports.deleteNow,
    deleteReport: reports.deleteReport,
    markDownloaded: reports.markDownloaded,
    reportUnopenable: reports.reportUnopenable,
    resume: polling.resume,
    $reset,
  };
});
