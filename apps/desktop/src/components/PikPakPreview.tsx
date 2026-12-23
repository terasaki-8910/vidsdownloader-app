// A file's picture, large, over the share picker: a second modal <dialog>, so Escape closes
// only this one. A click beside the controls or Enter (the key that opened it) closes it,
// the arrow keys go to the previous and next file, Space selects.
import { ChevronLeft, ChevronRight, X } from "lucide-react";
import { useEffect, useId, useRef, type KeyboardEvent, type MouseEvent } from "react";
import type { PikPakFile } from "../ipc/contract";
import { useT } from "../i18n/I18nContext";
import { formatByteSize, formatClockDuration, joinMeta } from "../lib/format";
import { IconButton } from "./IconButton";
import { PikPakPicture, type ToggleFile } from "./PikPakFiles";
import styles from "./PikPakPreview.module.css";

interface PikPakPreviewProps {
  file: PikPakFile;
  checked: boolean;
  hasPrevious: boolean;
  hasNext: boolean;
  onStep: (step: -1 | 1) => void;
  onToggle: ToggleFile;
  onClose: () => void;
}

export function PikPakPreview({ file, checked, hasPrevious, hasNext, onStep, onToggle, onClose }: PikPakPreviewProps) {
  const t = useT();
  const dialogRef = useRef<HTMLDialogElement>(null);
  const nameId = useId();

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog || dialog.open) return;
    dialog.showModal();
    dialog.focus();
  }, []);

  const close = () => dialogRef.current?.close();

  function handleKeyDown(e: KeyboardEvent<HTMLDialogElement>) {
    // Nothing typed here is for the picker behind.
    e.stopPropagation();
    const onControl = (e.target as Element).closest("button, input") !== null;
    const step = e.key === "ArrowLeft" || e.key === "ArrowUp" ? -1 : e.key === "ArrowRight" || e.key === "ArrowDown" ? 1 : 0;
    if (step !== 0) {
      e.preventDefault();
      if (step === -1 ? hasPrevious : hasNext) {
        // A button that is about to be disabled would lose the focus to the page.
        dialogRef.current?.focus();
        onStep(step);
      }
    } else if (e.key === " " && !onControl) {
      e.preventDefault();
      onToggle(file.id, !checked, false);
    } else if (e.key === "Enter" && !onControl) {
      e.preventDefault();
      if (!e.repeat) close();
    } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "a") {
      e.preventDefault();
    }
  }

  return (
    <dialog
      ref={dialogRef}
      tabIndex={-1}
      aria-modal="true"
      aria-labelledby={nameId}
      className={styles.preview}
      onKeyDown={handleKeyDown}
      onClose={onClose}
      onClick={(e: MouseEvent<HTMLDialogElement>) => {
        if (!(e.target as Element).closest("button, label")) close();
      }}
    >
      <div className={styles.stage}>
        <PikPakPicture key={file.id} file={file} iconSize={72} />
      </div>
      <div className={styles.caption}>
        <label className={styles.select}>
          <input type="checkbox" checked={checked} onChange={(e) => onToggle(file.id, e.target.checked, false)} />
          <span>{t.pikpak.selectFile}</span>
        </label>
        <div className={styles.text} aria-live="polite">
          <div id={nameId} className={styles.name}>
            {file.name}
          </div>
          <div className={styles.meta}>
            {joinMeta([
              file.size > 0 ? formatByteSize(file.size) : null,
              file.durationS === null ? null : formatClockDuration(file.durationS),
              file.saved ? t.pikpak.saved : null,
            ])}
          </div>
        </div>
        <div className={styles.buttons}>
          <IconButton label={t.pikpak.previous} disabled={!hasPrevious} onClick={() => onStep(-1)}>
            <ChevronLeft size={18} aria-hidden />
          </IconButton>
          <IconButton label={t.pikpak.next} disabled={!hasNext} onClick={() => onStep(1)}>
            <ChevronRight size={18} aria-hidden />
          </IconButton>
          <IconButton label={t.common.close} onClick={close}>
            <X size={18} aria-hidden />
          </IconButton>
        </div>
      </div>
    </dialog>
  );
}
