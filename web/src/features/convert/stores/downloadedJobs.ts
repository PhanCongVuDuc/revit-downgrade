import type { KeyValueStorage } from '@/shared/storage/safeStorage';

/** Where this browser remembers which finished jobs have already been downloaded. */
export const DOWNLOADED_JOBS_STORAGE_KEY = 'revit-downgrade.downloaded-jobs';
/** A finished job's output expires on the server within a few hours; older entries are dropped. */
export const DOWNLOADED_JOB_MAX_AGE_MS = 24 * 60 * 60 * 1000;

/**
 * Finished jobs whose download link this browser has clicked, by job id. Keeping this across reloads lets a visitor
 * return to `/job/:id` after trying the downloaded file in Revit and still report that it did not open.
 */
export function downloadedJobRegistry(storage: KeyValueStorage, now: () => number = Date.now) {
  function read(): Record<string, number> {
    try {
      const parsed: unknown = JSON.parse(storage.getItem(DOWNLOADED_JOBS_STORAGE_KEY) ?? '{}');
      if (typeof parsed !== 'object' || parsed === null) {
        return {};
      }
      const fresh = Object.entries(parsed).filter(
        ([, at]) => typeof at === 'number' && Number.isFinite(at) && now() - at <= DOWNLOADED_JOB_MAX_AGE_MS,
      );
      return Object.fromEntries(fresh);
    } catch {
      return {};
    }
  }

  function write(entries: Record<string, number>) {
    try {
      storage.setItem(DOWNLOADED_JOBS_STORAGE_KEY, JSON.stringify(entries));
    } catch {
      // Blocked or full storage only drops the flag after a reload; the active tab still keeps it in memory.
    }
  }

  return {
    add(jobId: string) {
      const entries = read();
      if (!(jobId in entries)) {
        write({ ...entries, [jobId]: now() });
      }
    },
    has(jobId: string): boolean {
      return jobId in read();
    },
    remove(jobId: string) {
      const entries = read();
      if (jobId in entries) {
        write(Object.fromEntries(Object.entries(entries).filter(([id]) => id !== jobId)));
      }
    },
  };
}
