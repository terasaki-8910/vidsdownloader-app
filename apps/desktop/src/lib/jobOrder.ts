import type { JobRow, JobState } from "../ipc/contract";

/** Where each state sits in the "finished first" order; a lower rank is shown higher. */
const FINISHED_FIRST_RANK: Record<JobState, number> = {
  Failed: 0,
  Canceled: 1,
  Done: 2,
  Probing: 3,
  Downloading: 3,
  PostProcessing: 3,
  Queued: 4,
  Ready: 4,
};

/**
 * The "finished first" order of the Downloads list: failed rows (they need a look), then canceled,
 * then done, then the rows being worked on, then the waiting ones. Rows of the same rank keep
 * the order they came in (the queue order), so the sort is stable. Returns a new array.
 */
export function orderFinishedFirst(jobs: readonly JobRow[]): JobRow[] {
  return jobs
    .map((job, index) => ({ job, index }))
    .sort((a, b) => FINISHED_FIRST_RANK[a.job.state] - FINISHED_FIRST_RANK[b.job.state] || a.index - b.index)
    .map(({ job }) => job);
}
