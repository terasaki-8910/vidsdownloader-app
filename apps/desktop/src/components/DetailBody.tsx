import { Play } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { ipc } from "../ipc";
import type { JobRow, Preset } from "../ipc/contract";
import { useT } from "../i18n/I18nContext";
import { joinMeta, formatDateTime } from "../lib/format";
import { getRowAction, type RowActionHandlers } from "../lib/rowAction";
import { isPlayablePath } from "../lib/media";
import { errorMessage } from "../lib/url";
import { useNavigation } from "../state/NavigationContext";
import { COMMENTS_ONLY_UNSUPPORTED, JobStateLine } from "./JobStateLine";
import { MiniPlayer } from "./MiniPlayer";
import { TransferRecord } from "./TransferRecord";
import secondaryStyles from "./SitesSection.module.css";
import styles from "./DetailBody.module.css";

interface DetailBodyProps extends RowActionHandlers {
  job: JobRow;
  preset: Preset | undefined;
}

/** The content shared by the wide detail panel and the narrow overlay sheet. */
export function DetailBody({ job, preset, onCancel, onRetry, onReveal, onLogin, onSaveAgain, onChooseMedia }: DetailBodyProps) {
  const t = useT();
  const { openInBrowser } = useNavigation();
  const copiedTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const [copyState, setCopyState] = useState<"idle" | "copied">("idle");
  const [copyError, setCopyError] = useState<string | null>(null);
  const title = job.details?.title ?? job.url;
  const sub = joinMeta([
    job.details?.uploader,
    job.details?.site,
    job.details?.publishedAt != null ? formatDateTime(job.details.publishedAt) : null,
  ]);
  const action = getRowAction(job, t, {
    onCancel,
    onRetry,
    onReveal,
    onLogin,
    onSaveAgain,
    onChooseMedia,
    onOpenInBrowser: () => void openInBrowser(job.url),
  });
  const failureText =
    job.state === "Failed" && job.error?.message && job.error.message !== COMMENTS_ONLY_UNSUPPORTED
      ? job.error.message
      : null;

  useEffect(() => {
    setCopyState("idle");
    setCopyError(null);
    if (copiedTimer.current !== null) clearTimeout(copiedTimer.current);
    return () => {
      if (copiedTimer.current !== null) clearTimeout(copiedTimer.current);
    };
  }, [job.id, failureText]);

  async function copyFailureText() {
    if (!failureText) return;
    setCopyError(null);
    try {
      await ipc.call("copy_text", { text: failureText });
      setCopyState("copied");
      if (copiedTimer.current !== null) clearTimeout(copiedTimer.current);
      copiedTimer.current = setTimeout(() => {
        setCopyState("idle");
        copiedTimer.current = null;
      }, 2_000);
    } catch (error) {
      setCopyState("idle");
      setCopyError(errorMessage(error));
    }
  }

  return (
    <div className={styles.body}>
      {job.state === "Done" &&
      job.outputPath &&
      isPlayablePath(job.outputPath) &&
      !job.skipped &&
      job.listCount == null ? (
        <MiniPlayer key={job.id} job={job} title={title} />
      ) : (
        <div className={styles.thumbLg}>
          {job.details?.thumbnailUrl ? (
            <img src={job.details.thumbnailUrl} alt="" />
          ) : (
            <Play size={28} aria-hidden />
          )}
        </div>
      )}

      <div>
        <h2 className={styles.title}>{title}</h2>
        {sub && <div className={styles.sub}>{sub}</div>}
      </div>

      <JobStateLine job={job} showPath={job.state !== "Done"} />

      {(preset || job.outputPath || failureText) && (
        <dl className={styles.kv}>
          {preset && (
            <>
              <dt>{t.detail.quality}</dt>
              <dd>{t.presets[preset]}</dd>
            </>
          )}
          {job.outputPath && (
            <>
              <dt>{t.detail.savedTo}</dt>
              <dd className={styles.path}>{job.outputPath}</dd>
            </>
          )}
          {failureText && (
            <>
              <dt>{t.detail.errorText}</dt>
              <dd className={styles.errorDetail}>
                <div className={styles.errorText} tabIndex={0} aria-label={t.detail.errorText}>
                  {failureText}
                </div>
                <button
                  type="button"
                  className={secondaryStyles.secondary}
                  onClick={() => void copyFailureText()}
                >
                  <span aria-live="polite">{copyState === "copied" ? t.detail.copied : t.detail.copyText}</span>
                </button>
                {copyError && (
                  <span role="alert" className={secondaryStyles.addError}>
                    {copyError}
                  </span>
                )}
              </dd>
            </>
          )}
        </dl>
      )}

      <TransferRecord job={job} />

      {action && (
        <div className={styles.actions}>
          <button
            type="button"
            className={action.kind === "login" ? styles.loginButton : styles.actionButton}
            onClick={action.onClick}
          >
            {action.icon}
            {action.label}
          </button>
        </div>
      )}
    </div>
  );
}
