// The share picker's files, grouped by folder, as picture cards or as rows. Every file is a
// <label> around a real checkbox, so Tab and Space work without anything of our own. A share
// can hold thousands of files: groups and files off screen are not rendered
// (content-visibility), and a file re-renders only when its own check changes.
import { Archive, File as FileIcon, Film, Image as ImageIcon, Maximize2, Music } from "lucide-react";
import { memo, useId, useState } from "react";
import type { PikPakFile, PikPakFileKind } from "../ipc/contract";
import { useT } from "../i18n/I18nContext";
import { formatByteSize, formatClockDuration } from "../lib/format";
import { totalSize, type FolderGroup } from "../lib/pikpak";
import styles from "./PikPakFiles.module.css";

export type PikPakView = "grid" | "list";

/** A file's check was changed; `range` is a Shift+click. */
export type ToggleFile = (id: string, checked: boolean, range: boolean) => void;

const KIND_ICONS: Record<PikPakFileKind, typeof Film> = {
  video: Film,
  image: ImageIcon,
  audio: Music,
  archive: Archive,
  other: FileIcon,
};

/** PikPak's preview picture, or an icon for the kind when there is none or it does not load. */
export function PikPakPicture({ file, iconSize }: { file: PikPakFile; iconSize: number }) {
  const [failedUrl, setFailedUrl] = useState<string | null>(null);
  const url = file.thumbnailUrl;
  if (url === null || url === failedUrl) {
    const Icon = KIND_ICONS[file.kind];
    return <Icon size={iconSize} strokeWidth={1.5} aria-hidden />;
  }
  return <img src={url} alt="" loading="lazy" decoding="async" referrerPolicy="no-referrer" onError={() => setFailedUrl(url)} />;
}

interface FileProps {
  file: PikPakFile;
  view: PikPakView;
  checked: boolean;
  onToggle: ToggleFile;
  onEnlarge: (id: string) => void;
}

const FileEntry = memo(function FileEntry({ file, view, checked, onToggle, onEnlarge }: FileProps) {
  const t = useT();
  const nameId = useId();
  const metaId = useId();
  const size = file.size > 0 ? formatByteSize(file.size) : "";
  const duration = file.durationS === null ? "" : formatClockDuration(file.durationS);

  const checkbox = (
    <input
      type="checkbox"
      className={styles.check}
      checked={checked}
      data-file={file.id}
      aria-labelledby={nameId}
      aria-describedby={metaId}
      onChange={(e) => onToggle(file.id, e.target.checked, (e.nativeEvent as MouseEvent).shiftKey)}
    />
  );

  if (view === "list") {
    return (
      <label className={`${styles.row} ${checked ? styles.rowSelected : ""}`}>
        {checkbox}
        <span className={styles.rowFrame}>
          <PikPakPicture file={file} iconSize={18} />
        </span>
        <span id={nameId} className={styles.rowName} title={file.name}>
          {file.name}
        </span>
        <span id={metaId} className={styles.rowMeta}>
          <span className={styles.rowSaved}>{file.saved ? t.pikpak.saved : ""}</span>
          <span className={styles.rowDuration}>{duration}</span>
          <span className={styles.rowSize}>{size}</span>
        </span>
      </label>
    );
  }

  return (
    <div className={`${styles.card} ${checked ? styles.cardSelected : ""}`}>
      <label className={styles.cardLabel}>
        {checkbox}
        <span className={styles.frame}>
          <PikPakPicture file={file} iconSize={30} />
          {duration && <span className={styles.duration}>{duration}</span>}
        </span>
        <span id={nameId} className={styles.name} title={file.name}>
          {file.name}
        </span>
        <span id={metaId} className={styles.meta}>
          {size}
          {file.saved && <span className={styles.saved}>{t.pikpak.saved}</span>}
        </span>
      </label>
      <button
        type="button"
        className={styles.enlarge}
        title={t.pikpak.enlarge}
        aria-label={t.pikpak.enlargeName(file.name)}
        data-enlarge={file.id}
        onClick={() => onEnlarge(file.id)}
      >
        <Maximize2 size={15} aria-hidden />
      </button>
    </div>
  );
});

interface SelectHeadProps {
  label: string;
  /** Where the label alone does not say what the check does. */
  accessibleName?: string;
  title?: string;
  count: number;
  /** How many of the `count` files are selected. */
  chosen: number;
  size: number;
  onSelect: (checked: boolean) => void;
}

/** One check for several files, with their count and size: a folder's heading, or all of them. */
export function SelectHead({ label, accessibleName, title, count, chosen, size, onSelect }: SelectHeadProps) {
  const t = useT();
  const all = chosen === count;
  return (
    <div className={styles.groupHead}>
      <label className={styles.groupLabel}>
        <input
          type="checkbox"
          className={styles.groupCheck}
          checked={all}
          aria-label={accessibleName}
          ref={(input) => {
            if (input) input.indeterminate = !all && chosen > 0;
          }}
          onChange={() => onSelect(!all)}
        />
        <span className={styles.groupPath} title={title}>
          {label}
        </span>
      </label>
      <span className={styles.groupMeta}>{t.pikpak.groupMeta(count, formatByteSize(size))}</span>
    </div>
  );
}

interface PikPakFilesProps {
  groups: FolderGroup[];
  view: PikPakView;
  selected: ReadonlySet<string>;
  onToggle: ToggleFile;
  onSelectMany: (ids: string[], checked: boolean) => void;
  onEnlarge: (id: string) => void;
}

/** A guess at a group's height until it has been rendered once. */
function estimatedHeight(count: number, view: PikPakView): number {
  return 40 + (view === "list" ? count * 44 : Math.ceil(count / 4) * 186);
}

export function PikPakFiles({ groups, view, selected, onToggle, onSelectMany, onEnlarge }: PikPakFilesProps) {
  const t = useT();
  return (
    <>
      {groups.map((group) => {
        const path = group.path.join(" / ");
        const chosen = group.files.filter((file) => selected.has(file.id)).length;
        return (
          <section
            key={group.key}
            className={styles.group}
            style={{ containIntrinsicSize: `auto ${estimatedHeight(group.files.length, view)}px` }}
            aria-label={path || undefined}
          >
            {group.path.length > 0 && (
              <SelectHead
                label={path}
                accessibleName={t.pikpak.selectFolder(path)}
                title={path}
                count={group.files.length}
                chosen={chosen}
                size={totalSize(group.files)}
                onSelect={(checked) => onSelectMany(group.files.map((file) => file.id), checked)}
              />
            )}
            <div className={view === "list" ? styles.rows : styles.grid}>
              {group.files.map((file) => (
                <FileEntry
                  key={file.id}
                  file={file}
                  view={view}
                  checked={selected.has(file.id)}
                  onToggle={onToggle}
                  onEnlarge={onEnlarge}
                />
              ))}
            </div>
          </section>
        );
      })}
    </>
  );
}
