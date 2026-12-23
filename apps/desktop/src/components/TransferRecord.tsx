// A PikPak download's record in the detail view, folded away: when it started, failed, got a
// new link and finished. Jobs that keep no record (yt-dlp's) show nothing.
import { useEffect, useRef, useState } from "react";
import { ipc } from "../ipc";
import type { JobRow, TransferLogEntry } from "../ipc/contract";
import { useT } from "../i18n/I18nContext";
import type { Translations } from "../i18n/types";
import { formatByteSize, formatDateTime, formatSpeed } from "../lib/format";
import secondaryStyles from "./SitesSection.module.css";
import styles from "./TransferRecord.module.css";

/** "HH:MM:SS" in local time. */
function clock(unixSeconds: number): string {
  return new Date(unixSeconds * 1000).toTimeString().slice(0, 8);
}

/** The HTTP status and message of a line, "" when it has neither. */
function detailOf(entry: TransferLogEntry): string {
  const status = entry.httpStatus === null ? "" : `HTTP ${entry.httpStatus}`;
  return [status, entry.message].filter(Boolean).join(" · ");
}

function summaryOf(entries: TransferLogEntry[], t: Translations): string {
  const count = (kind: TransferLogEntry["kind"]) => entries.filter((entry) => entry.kind === kind).length;
  const speeds = entries.flatMap((entry) => (entry.bytesPerS === null ? [] : [entry.bytesPerS]));
  const speed = speeds.length > 0 ? formatSpeed(speeds[speeds.length - 1]) : null;
  return t.pikpak.record.summary(count("retry"), count("linkRefreshed"), speed);
}

function asText(entries: TransferLogEntry[], t: Translations): string {
  const lines = entries.map((entry) =>
    [
      `${formatDateTime(entry.at)}:${clock(entry.at).slice(6)}`,
      t.pikpak.record.kinds[entry.kind],
      formatByteSize(entry.downloadedBytes),
      entry.bytesPerS === null ? "-" : formatSpeed(entry.bytesPerS),
      detailOf(entry),
    ].join("\t"),
  );
  return [summaryOf(entries, t), ...lines].join("\n");
}

export function TransferRecord({ job }: { job: JobRow }) {
  const t = useT();
  const [loaded, setLoaded] = useState<{ id: number; entries: TransferLogEntry[] } | null>(null);
  const [copied, setCopied] = useState(false);
  const copiedTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);

  // Read again when the row changes state or starts or ends a wait; progress does not.
  useEffect(() => {
    let current = true;
    ipc.call("job_transfer_log", { id: job.id }).then(
      (entries) => {
        if (current) setLoaded({ id: job.id, entries });
      },
      () => {},
    );
    return () => {
      current = false;
    };
  }, [job.id, job.state, job.retry?.count, job.retry?.resumeAt]);

  useEffect(() => () => clearTimeout(copiedTimer.current), []);

  const entries = loaded?.id === job.id ? loaded.entries : [];
  if (entries.length === 0) return null;

  async function copy() {
    try {
      await ipc.call("copy_text", { text: asText(entries, t) });
    } catch {
      return;
    }
    setCopied(true);
    clearTimeout(copiedTimer.current);
    copiedTimer.current = setTimeout(() => setCopied(false), 2000);
  }

  const text = t.pikpak.record;
  return (
    <details className={styles.record} key={job.id}>
      <summary>{text.title}</summary>
      <p className={styles.summary}>{summaryOf(entries, t)}</p>
      <table className={styles.table}>
        <thead>
          <tr>
            <th scope="col">{text.time}</th>
            <th scope="col">{text.event}</th>
            <th scope="col" className={styles.number}>
              {text.saved}
            </th>
            <th scope="col" className={styles.number}>
              {text.speed}
            </th>
          </tr>
        </thead>
        {entries.map((entry, index) => {
          const detail = detailOf(entry);
          return (
            <tbody key={index}>
              <tr>
                <td title={formatDateTime(entry.at)}>{clock(entry.at)}</td>
                <td className={entry.kind === "error" ? styles.error : undefined}>{text.kinds[entry.kind]}</td>
                <td className={styles.number}>{formatByteSize(entry.downloadedBytes)}</td>
                <td className={styles.number}>{entry.bytesPerS === null ? "-" : formatSpeed(entry.bytesPerS)}</td>
              </tr>
              {detail && (
                <tr className={styles.detailRow}>
                  <td />
                  <td colSpan={3}>{detail}</td>
                </tr>
              )}
            </tbody>
          );
        })}
      </table>
      <button type="button" className={`${secondaryStyles.secondary} ${styles.copy}`} onClick={() => void copy()}>
        <span aria-live="polite">{copied ? t.detail.copied : text.copy}</span>
      </button>
    </details>
  );
}
