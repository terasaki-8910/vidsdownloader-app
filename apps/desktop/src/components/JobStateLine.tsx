import { AlertTriangle, Check, ListPlus } from "lucide-react";
import { useEffect, useState } from "react";
import type { JobRow, RetryWait } from "../ipc/contract";
import { useT } from "../i18n/I18nContext";
import type { Translations } from "../i18n/types";
import { formatClockDuration, formatMonthDay, formatShortTime, formatSpeed, isSameDay } from "../lib/format";
import { hasSavedFile, savedNote, skipReasonText } from "../lib/jobNote";
import styles from "./JobStateLine.module.css";

export const COMMENTS_ONLY_UNSUPPORTED = "Only niconico and Bilibili have comments to extract";

/**
 * The row's (and the detail panel's) state line: progress while active, a
 * moving segment while probing/post-processing, plain status text while
 * queued/canceled, the short per-category error while failed, or the saved
 * path while done. Shared so the queue row and the detail panel never
 * disagree about what a given job's state looks like.
 */
export function JobStateLine({ job, showPath = true }: { job: JobRow; showPath?: boolean }) {
  const t = useT();

  if (job.alreadySaved) {
    const { savedAt, fileMissing } = job.alreadySaved;
    const detail = fileMissing
      ? t.queue.fileMissing
      : savedAt != null
        ? t.queue.savedOn(savedAt, new Date())
        : null;
    return (
      <div className={styles.state}>
        <span>{detail ? `${t.queue.alreadySaved} · ${detail}` : t.queue.alreadySaved}</span>
      </div>
    );
  }

  // A skipped job with no file keeps this line; one that saved a file shows as saved below.
  if (job.skipped && !hasSavedFile(job)) {
    return (
      <div className={styles.state}>
        <span>{t.queue.skipped(skipReasonText(job.skipped, t))}</span>
      </div>
    );
  }

  if (job.retry && (job.state === "Downloading" || job.state === "Probing")) {
    return <RetryLine progress={job.progress} retry={job.retry} />;
  }

  switch (job.state) {
    case "Downloading": {
      const percent = job.progress == null ? null : Math.round(job.progress * 100);
      return (
        <div className={styles.prog}>
          <div
            className={`${styles.bar} ${percent == null ? styles.indeterminate : ""}`}
            role="progressbar"
            aria-label={t.queue.downloading}
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={percent ?? undefined}
          >
            <span style={percent == null ? undefined : { width: `${percent}%` }} />
          </div>
          <div className={styles.pstat}>
            <span>{percent == null ? t.queue.downloading : `${percent}%`}</span>
            {job.speedBytesPerS != null && <span>{formatSpeed(job.speedBytesPerS)}</span>}
            {job.etaS != null && <span>{t.queue.remaining(formatClockDuration(job.etaS))}</span>}
          </div>
        </div>
      );
    }

    case "Probing":
    case "PostProcessing":
      return (
        <div className={styles.prog}>
          <div className={`${styles.bar} ${styles.busy}`}>
            <span />
          </div>
          <div className={styles.pstat}>
            <span>{job.phase === "pageSearch" ? t.queue.pageSearch : job.state === "Probing" ? t.queue.probing : t.queue.postProcessing}</span>
          </div>
        </div>
      );

    case "Queued":
    case "Ready":
      return (
        <div className={styles.state}>
          <span>{t.queue.queued}</span>
        </div>
      );

    case "Failed":
      // Waiting for the user's choice, not a failure: the plain line, like a skipped job,
      // with the row's 「選ぶ」 button as the action.
      if (job.error?.category === "PageMediaChoice" && job.pageMediaChoices.length > 0) {
        return (
          <div className={styles.state}>
            <span>{t.pageMedia.foundCount(job.pageMediaChoices.length)}</span>
          </div>
        );
      }
      const unnamed = job.error?.category === "Unknown" ? job.error.message : undefined;
      const pikpakReason = unnamed === undefined ? null : pikpakError(unnamed, t);
      return (
        <div className={`${styles.state} ${styles.err}`}>
          <AlertTriangle size={14} aria-hidden />
          {pikpakReason ? (
            <span title={unnamed}>{pikpakReason}</span>
          ) : (
            <span title={unnamed}>{job.error?.message === COMMENTS_ONLY_UNSUPPORTED ? t.queue.commentsOnlyUnsupported : job.error ? t.errors[job.error.category] : t.errors.Unknown}</span>
          )}
        </div>
      );

    case "Canceled":
      return (
        <div className={styles.state}>
          <span>{t.queue.canceled}</span>
        </div>
      );

    case "Done":
      if (job.commentsCount != null) {
        return <div className={styles.state}><Check size={14} aria-hidden /><span>{t.queue.commentsOnly(job.commentsCount)}</span>{showPath && job.outputPath && <span className={styles.path}>{job.outputPath}</span>}</div>;
      }
      if (job.listCount != null) {
        return (
          <div className={styles.state}>
            <ListPlus size={14} aria-hidden />
            <span>{t.queue.listAdded(job.listCount, job.listTotal)}</span>
          </div>
        );
      }
      return (
        <div className={styles.state}>
          <Check size={14} aria-hidden />
          <span>{t.queue.done}</span>
          {job.skipped && <span>{`· ${savedNote(job.skipped, t)}`}</span>}
          {showPath && job.outputPath && <span className={styles.path}>{job.outputPath}</span>}
        </div>
      );

    default:
      return null;
  }
}

/** Columns a text takes, a full-width character counting two; longer reasons are left out. */
const REASON_COLUMNS = 44;

function columns(text: string): number {
  return Array.from(text).reduce((sum, char) => sum + (char.charCodeAt(0) > 0x2e7f ? 2 : 1), 0);
}

/** What the core's message says about an error of PikPak's that has no category. */
function pikpakError(message: string, t: Translations): string | null {
  if (message.startsWith("PikPak gives no download link")) return t.pikpak.noLink;
  const match = /^PikPak refused the request \((-?\d+) ([^)]*)\): /.exec(message);
  if (!match) return null;
  const [, code, error] = match;
  return t.pikpak.refused(error ? `${error} ${code}` : code);
}

function retryReason({ category, httpStatus, reason }: RetryWait, t: Translations): string {
  if (category === "DailyLimit") return t.pikpak.limitReset;
  if (httpStatus !== null) return `HTTP ${httpStatus}`;
  if (category === "Network") return t.pikpak.retryNetwork;
  // Shown while it waits for other copies to be deleted; the error's own text tells what to do.
  if (category === "DriveFull") return t.pikpak.retryDriveFull;
  if (category === "RateLimited") return t.pikpak.retryBusy;
  const pikpakReason = category === "Unknown" ? pikpakError(reason, t) : null;
  if (pikpakReason) return pikpakReason;
  return columns(t.errors[category]) <= REASON_COLUMNS ? t.errors[category] : t.pikpak.retryError;
}

/** When a wait for PikPak's limit ends: the time, and the day when it is not today. */
function limitWaitText(resumeAt: number, now: Date, t: Translations): string {
  const tomorrow = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1);
  const day = isSameDay(resumeAt, now)
    ? null
    : isSameDay(resumeAt, tomorrow)
      ? "tomorrow"
      : formatMonthDay(resumeAt);
  return t.pikpak.limitWait(formatShortTime(resumeAt), day);
}

/**
 * Waiting to try again by itself: the bar stands where it stopped. The seconds count down,
 * and once they are over it may still wait for its turn. A wait for PikPak's limit is hours
 * long, so it names the time instead and only looks again when the day changes.
 */
function RetryLine({ progress, retry }: { progress: number | null; retry: RetryWait }) {
  const t = useT();
  const { count, resumeAt, queued } = retry;
  const forLimit = retry.category === "DailyLimit";
  const [now, setNow] = useState(() => Date.now());

  useEffect(() => {
    if (queued || forLimit) return undefined;
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [resumeAt, queued, forLimit]);

  // "Tomorrow" turns into today at midnight.
  const [today, setToday] = useState(() => new Date());
  useEffect(() => {
    if (queued || !forLimit) return undefined;
    const next = new Date(today.getFullYear(), today.getMonth(), today.getDate() + 1);
    const timer = setTimeout(() => setToday(new Date()), Math.max(1000, next.getTime() - Date.now()));
    return () => clearTimeout(timer);
  }, [queued, forLimit, today]);

  const percent = progress == null ? 0 : Math.round(progress * 100);
  return (
    <div className={styles.prog}>
      <div
        className={`${styles.bar} ${styles.waiting}`}
        role="progressbar"
        aria-label={t.queue.downloading}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={percent}
      >
        <span style={{ width: `${percent}%` }} />
      </div>
      <div className={styles.pstat}>
        {forLimit && !queued ? (
          <span title={retry.reason}>{limitWaitText(resumeAt, new Date(), t)}</span>
        ) : (
          <span>
            {queued
              ? t.pikpak.retryTurn(count)
              : `${t.pikpak.retryWait(count, Math.max(0, Math.ceil(resumeAt - now / 1000)))} · `}
            <span title={retry.reason}>{retryReason(retry, t)}</span>
          </span>
        )}
      </div>
    </div>
  );
}
