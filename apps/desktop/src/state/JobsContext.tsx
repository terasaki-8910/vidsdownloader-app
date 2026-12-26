import { createContext, useCallback, useContext, useEffect, useState, type ReactNode } from "react";
import type { CollectMethodRef, Commands, JobRow, Preset } from "../ipc/contract";
import { ipc } from "../ipc";
import { isPikPakShareUrl } from "../lib/pikpak";
import { localTzOffsetSeconds } from "../lib/time";
import { usePikPak } from "./PikPakContext";

/** enqueue_page_images' arguments without the UTC offset, which this context adds. */
export type PageImagesRequest = Omit<Commands["enqueue_page_images"]["args"], "tzOffsetSeconds">;
/** enqueue_page_media's arguments without the UTC offset, which this context adds. */
export type PageMediaRequest = Omit<Commands["enqueue_page_media"]["args"], "tzOffsetSeconds">;

/** What an addition may bring with it. */
export interface AddOptions {
  /** The collect method the URLs came from; its folder and quality then apply. */
  method?: CollectMethodRef;
  /** The folder to save in, before the method's and the download folder. */
  destDir?: string | null;
}

interface JobsContextValue {
  jobs: JobRow[];
  /**
   * The preset a job was enqueued with, known only for jobs added during this
   * session (see the report: JobRow carries no preset field, so the detail
   * panel's "quality" row has nothing to show for jobs that already existed
   * before the webview started, e.g. restored from a previous run).
   */
  presetFor: (id: number) => Preset | undefined;
  /**
   * Queues the URLs and resolves to the job ids. PikPak share links are not queued: they open
   * the share picker, where the files are chosen (so only call this for a click of the user's).
   */
  enqueue: (urls: string[], preset: Preset, options?: AddOptions) => Promise<number[]>;
  /**
   * The folder the Downloads view adds to, until it is changed again; null for the download
   * folder. It lasts as long as the app runs and concerns nothing added elsewhere.
   */
  destination: string | null;
  setDestination: (path: string | null) => void;
  /** Queues one job that saves the chosen images of a page directly; resolves to its id. */
  enqueuePageImages: (page: PageImagesRequest) => Promise<number>;
  /** Queues one direct-stream job per item and resolves to their ids. */
  enqueuePageMedia: (request: PageMediaRequest) => Promise<number[]>;
  cancel: (id: number) => Promise<void>;
  retry: (id: number) => Promise<void>;
  choosePageMedia: (id: number, url: string) => Promise<void>;
  /** Downloads a video that was skipped because it is already saved. */
  saveAgain: (id: number) => Promise<void>;
}

const JobsContext = createContext<JobsContextValue | null>(null);

export function JobsProvider({ children }: { children: ReactNode }) {
  const [jobs, setJobs] = useState<JobRow[]>([]);
  const [presetByJobId, setPresetByJobId] = useState<Record<number, Preset>>({});
  const [destination, setDestination] = useState<string | null>(null);
  const { openShare } = usePikPak();

  useEffect(() => {
    // Rows that arrive as events before the snapshot are newer than it, so the
    // snapshot must not overwrite them.
    let snapshotLoaded = false;
    const earlyRows = new Map<number, JobRow>();
    // Likewise a removal that arrives before the snapshot: the snapshot may still list it.
    const removedEarly = new Set<number>();
    // A "queue-resync" is a newer snapshot than the one still on its way (if it is).
    let resynced = false;

    const unsubscribe = ipc.on("job-updated", (row) => {
      if (!snapshotLoaded) earlyRows.set(row.id, row);
      setJobs((prev) => {
        const idx = prev.findIndex((j) => j.id === row.id);
        if (idx === -1) return [...prev, row];
        const next = prev.slice();
        next[idx] = row;
        return next;
      });
    });

    // A row left the queue for good. Removing a thousand rows sends a thousand of these within a
    // moment, so the ids are collected and applied together: one filter of the list and one of
    // the presets per flush, 50 ms after the first id of a burst (one timer at a time).
    const removedIds = new Set<number>();
    let flushTimer: ReturnType<typeof setTimeout> | null = null;

    function flushRemoved() {
      flushTimer = null;
      if (removedIds.size === 0) return;
      const gone = new Set(removedIds);
      removedIds.clear();
      setJobs((prev) => prev.filter((j) => !gone.has(j.id)));
      setPresetByJobId((prev) => {
        if (![...gone].some((id) => id in prev)) return prev;
        const next = { ...prev };
        for (const id of gone) delete next[id];
        return next;
      });
    }

    const unsubscribeRemoved = ipc.on("job-removed", ({ id }) => {
      // The bookkeeping for the snapshot stays immediate.
      if (!snapshotLoaded) {
        earlyRows.delete(id);
        removedEarly.add(id);
      }
      removedIds.add(id);
      flushTimer ??= setTimeout(flushRemoved, 50);
    });

    // The backend's event bridge fell behind and lost events (e.g. a large removal while it was
    // busy with a progress update), so the whole queue replaces the list, as a loaded snapshot.
    const unsubscribeResync = ipc.on("queue-resync", (rows) => {
      snapshotLoaded = true;
      resynced = true;
      earlyRows.clear();
      removedEarly.clear();
      setJobs(rows);
    });

    void ipc.call("queue_snapshot", {}).then((snapshot) => {
      if (resynced) return; // a resync arrived first; it is newer than this snapshot
      snapshotLoaded = true;
      const kept = snapshot.filter((row) => !removedEarly.has(row.id));
      const merged = kept.map((row) => earlyRows.get(row.id) ?? row);
      const known = new Set(kept.map((row) => row.id));
      for (const row of earlyRows.values()) {
        if (!known.has(row.id)) merged.push(row);
      }
      setJobs(merged);
    });

    return () => {
      unsubscribe();
      unsubscribeRemoved();
      unsubscribeResync();
      if (flushTimer !== null) clearTimeout(flushTimer);
    };
  }, []);

  const presetFor = useCallback(
    (id: number) => presetByJobId[id],
    [presetByJobId],
  );

  const enqueue = useCallback(async (requested: string[], preset: Preset, { method, destDir }: AddOptions = {}) => {
    const urls = requested.filter((url) => !isPikPakShareUrl(url));
    if (urls.length < requested.length) {
      for (const url of requested.filter(isPikPakShareUrl)) openShare(url, destDir);
      if (urls.length === 0) return [];
    }
    // Computed here, once, for every caller (the URL bar and the clipboard
    // banner both go through this method).
    const tzOffsetSeconds = localTzOffsetSeconds();
    const ids = await ipc.call("enqueue_urls", { urls, preset, tzOffsetSeconds, method, destDir });
    setPresetByJobId((prev) => {
      const next = { ...prev };
      for (const id of ids) next[id] = preset;
      return next;
    });
    return ids;
  }, [openShare]);

  const enqueuePageImages = useCallback(
    (page: PageImagesRequest) => ipc.call("enqueue_page_images", { ...page, tzOffsetSeconds: localTzOffsetSeconds() }),
    [],
  );

  const enqueuePageMedia = useCallback(async (request: PageMediaRequest) => {
    const ids = await ipc.call("enqueue_page_media", { ...request, tzOffsetSeconds: localTzOffsetSeconds() });
    setPresetByJobId((prev) => {
      const next = { ...prev };
      for (const id of ids) next[id] = request.preset;
      return next;
    });
    return ids;
  }, []);

  const cancel = useCallback(async (id: number) => {
    await ipc.call("cancel_job", { id });
  }, []);

  const retry = useCallback(async (id: number) => {
    await ipc.call("retry_job", { id });
  }, []);

  const choosePageMedia = useCallback(async (id: number, url: string) => {
    await ipc.call("page_media_choose", { jobId: id, url });
  }, []);

  const saveAgain = useCallback(async (id: number) => {
    await ipc.call("save_again", { id });
  }, []);

  return (
    <JobsContext.Provider value={{ jobs, presetFor, enqueue, destination, setDestination, enqueuePageImages, enqueuePageMedia, cancel, retry, choosePageMedia, saveAgain }}>
      {children}
    </JobsContext.Provider>
  );
}

export function useJobs(): JobsContextValue {
  const ctx = useContext(JobsContext);
  if (!ctx) throw new Error("useJobs() used outside <JobsProvider>");
  return ctx;
}
