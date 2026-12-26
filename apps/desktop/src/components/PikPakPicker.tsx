// The share picker: the files of a PikPak share, chosen by picture and title before anything
// is queued. A modal <dialog> like SourceOptionsDialog (Escape and a backdrop click close
// it), large, with a fixed header, toolbar and footer around the scrolling files. It works
// while the listing is still going on; files that arrive never change the selection.
import { LayoutGrid, List, Search, TriangleAlert, X } from "lucide-react";
import {
  useCallback,
  useDeferredValue,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type FormEvent,
  type KeyboardEvent,
  type MouseEvent,
  type ReactNode,
} from "react";
import { useT } from "../i18n/I18nContext";
import { formatByteSize } from "../lib/format";
import {
  countKinds,
  groupByFolder,
  kindGroup,
  matchesQuery,
  normalizeText,
  totalSize,
  type KindFilter,
} from "../lib/pikpak";
import { errorMessage } from "../lib/url";
import { usePikPak, type PikPakSession } from "../state/PikPakContext";
import { useSettings } from "../state/SettingsContext";
import { FolderMenu } from "./FolderMenu";
import { IconButton } from "./IconButton";
import { PikPakFiles, SelectHead, type PikPakView, type ToggleFile } from "./PikPakFiles";
import { PikPakPreview } from "./PikPakPreview";
import styles from "./PikPakPicker.module.css";

const VIEW_KEY = "pikpak.view";
const KINDS: KindFilter[] = ["video", "image", "other", "all"];

function storedView(): PikPakView {
  try {
    return localStorage.getItem(VIEW_KEY) === "list" ? "list" : "grid";
  } catch {
    return "grid";
  }
}

/** The value, changing at most once per `ms` (a live region must not chatter). */
function useThrottled<T>(value: T, ms: number): T {
  const [shown, setShown] = useState(value);
  const changedAt = useRef(0);
  useEffect(() => {
    if (value === shown) return undefined;
    const timer = setTimeout(
      () => {
        changedAt.current = Date.now();
        setShown(value);
      },
      Math.max(0, changedAt.current + ms - Date.now()),
    );
    return () => clearTimeout(timer);
  }, [value, shown, ms]);
  return shown;
}

function isTextField(target: EventTarget): boolean {
  return target instanceof HTMLInputElement && ["search", "password", "text"].includes(target.type);
}

interface PikPakPickerProps {
  session: PikPakSession;
  /** The chosen files are in the queue and the picker is closing. */
  onQueued: () => void;
  onLogin: (selected: string[]) => void;
}

export function PikPakPicker({ session, onQueued, onLogin }: PikPakPickerProps) {
  const t = useT();
  const { account, reopen, openWhole, closeShare, chooseDestDir, enqueue } = usePikPak();
  const { settings } = useSettings();
  const dialogRef = useRef<HTMLDialogElement>(null);
  const bodyRef = useRef<HTMLDivElement>(null);
  const passCodeRef = useRef<HTMLInputElement>(null);
  const pressedBackdrop = useRef(false);
  const titleId = useId();
  const passCodeId = useId();
  const kindName = useId();
  const viewName = useId();

  const [selected, setSelected] = useState<ReadonlySet<string>>(() => new Set(session.initialSelected));
  const [query, setQuery] = useState("");
  const [kindChoice, setKindChoice] = useState<KindFilter | null>(null);
  const [view, setView] = useState<PikPakView>(storedView);
  const [wholeShare, setWholeShare] = useState(session.whole);
  const [enlarged, setEnlarged] = useState<string | null>(null);
  const [scrollTo, setScrollTo] = useState<string | null>(null);
  const [passCode, setPassCode] = useState("");
  const [busy, setBusy] = useState(false);
  const [queueError, setQueueError] = useState<string | null>(null);

  const { listing, files, opening } = session;
  const problem = listing?.status === "failed" ? listing.problem : null;
  const needsPassCode = problem?.kind === "passCodeRequired" || problem?.kind === "passCodeWrong";

  const focusFolderId = wholeShare ? null : (listing?.focusFolderId ?? null);
  const scope = useMemo(
    () => (focusFolderId === null ? files : files.filter((file) => file.folderIds.includes(focusFolderId))),
    [files, focusFolderId],
  );
  const counts = useMemo(() => countKinds(scope), [scope]);
  const allCounts = useMemo(() => countKinds(files), [files]);
  const kind: KindFilter =
    kindChoice !== null && (kindChoice === "all" || counts[kindChoice] > 0)
      ? kindChoice
      : counts.video > 0
        ? "video"
        : "all";
  const deferredQuery = useDeferredValue(query);
  const needle = normalizeText(deferredQuery.trim());
  const groups = useMemo(
    () =>
      groupByFolder(
        scope.filter((file) => (kind === "all" || kindGroup(file.kind) === kind) && matchesQuery(file, needle)),
      ),
    [scope, kind, needle],
  );
  /** The files on screen, in the order they are shown. */
  const shown = useMemo(() => groups.flatMap((group) => group.files), [groups]);
  const shownSize = useMemo(() => totalSize(shown), [shown]);

  const chosen = useMemo(() => files.filter((file) => selected.has(file.id)), [files, selected]);
  const chosenShown = useMemo(() => shown.filter((file) => selected.has(file.id)).length, [shown, selected]);
  const hidden = chosen.length - chosenShown;

  // For the callbacks the files keep: their identity must not change with these.
  const shownRef = useRef(shown);
  const kindRef = useRef(kind);
  useEffect(() => {
    shownRef.current = shown;
    kindRef.current = kind;
  });
  const anchor = useRef<string | null>(null);

  const setMany = useCallback((ids: string[], checked: boolean) => {
    // Once something is chosen, a video arriving late must not switch the filter.
    setKindChoice((current) => current ?? kindRef.current);
    setSelected((current) => {
      const next = new Set(current);
      for (const id of ids) {
        if (checked) next.add(id);
        else next.delete(id);
      }
      return next;
    });
  }, []);

  const toggle = useCallback<ToggleFile>(
    (id, checked, range) => {
      const ids = shownRef.current.map((file) => file.id);
      const from = range && anchor.current !== null ? ids.indexOf(anchor.current) : -1;
      const to = ids.indexOf(id);
      if (from >= 0 && to >= 0) {
        setMany(ids.slice(Math.min(from, to), Math.max(from, to) + 1), checked);
      } else {
        anchor.current = id;
        setMany([id], checked);
      }
    },
    [setMany],
  );

  // The file the opened URL pointed at: selected and scrolled to, once, when it arrives.
  const focusDone = useRef(session.initialSelected.length > 0);
  useEffect(() => {
    const id = listing?.focusFileId;
    if (!id || focusDone.current) return;
    const file = files.find((candidate) => candidate.id === id);
    if (!file) return;
    focusDone.current = true;
    setSelected((current) => new Set(current).add(id));
    setKindChoice((current) => {
      const now = current ?? kindRef.current;
      return now === "all" || now === kindGroup(file.kind) ? current : kindGroup(file.kind);
    });
    setScrollTo(id);
  }, [listing?.focusFileId, files]);

  useEffect(() => {
    if (scrollTo === null) return;
    const find = () => bodyRef.current?.querySelector(`[data-file="${CSS.escape(scrollTo)}"]`);
    if (!find()) return;
    find()?.scrollIntoView({ block: "center" });
    // Once more: what was off screen had only a guessed height until now.
    const frame = requestAnimationFrame(() => {
      find()?.scrollIntoView({ block: "center" });
      setScrollTo(null);
    });
    return () => cancelAnimationFrame(frame);
  }, [scrollTo, shown]);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog || dialog.open) return;
    dialog.showModal();
    dialog.focus();
  }, []);

  type Phase = "files" | "passCode" | "opening" | "unavailable" | "network" | "other" | "empty";
  const phase: Phase =
    files.length > 0
      ? "files"
      : needsPassCode
        ? "passCode"
        : opening || listing?.status === "listing"
          ? "opening"
          : problem?.kind === "unavailable" || problem?.kind === "notAShare"
            ? "unavailable"
            : problem?.kind === "network"
              ? "network"
              : problem || session.error !== null
                ? "other"
                : "empty";

  // A control that left with its state must not leave the keys going nowhere.
  useEffect(() => {
    if (phase === "passCode") passCodeRef.current?.focus();
    else if (!dialogRef.current?.contains(document.activeElement)) dialogRef.current?.focus();
  }, [phase]);

  const close = () => dialogRef.current?.close();

  function showWholeShare() {
    setWholeShare(true);
    if (listing?.folderOnly) openWhole();
    // The button leaves with the line it is on.
    dialogRef.current?.focus();
  }

  function chooseView(next: PikPakView) {
    setView(next);
    try {
      localStorage.setItem(VIEW_KEY, next);
    } catch {
      // The choice then lasts as long as the picker.
    }
  }

  async function queue() {
    if (busy || chosen.length === 0) return;
    setBusy(true);
    setQueueError(null);
    try {
      await enqueue(chosen.map((file) => file.id));
      close();
      onQueued();
    } catch (error) {
      setQueueError(t.pikpak.queueFailed(errorMessage(error)));
      setBusy(false);
    }
  }

  function submitPassCode(e: FormEvent) {
    e.preventDefault();
    if (passCode !== "" && !opening) reopen(passCode);
  }

  function handleKeyDown(e: KeyboardEvent<HTMLDialogElement>) {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "a" && !isTextField(e.target)) {
      e.preventDefault();
      if (phase === "files") setMany(shown.map((file) => file.id), true);
    }
  }

  const enlargedIndex = enlarged === null ? -1 : shown.findIndex((file) => file.id === enlarged);
  const enlargedFile = enlargedIndex < 0 ? null : shown[enlargedIndex];
  const openedFrom = useRef<string | null>(null);
  const enlargedRef = useRef<string | null>(null);

  const enlarge = useCallback((id: string) => {
    openedFrom.current = id;
    enlargedRef.current = id;
    setEnlarged(id);
  }, []);

  function step(direction: -1 | 1) {
    const next = shown[enlargedIndex + direction];
    if (!next) return;
    enlargedRef.current = next.id;
    setEnlarged(next.id);
  }

  function closeEnlarged() {
    const last = enlargedRef.current;
    setEnlarged(null);
    // The dialog hands the focus back to where it came from; follow the arrows instead.
    if (last !== null && last !== openedFrom.current) {
      requestAnimationFrame(() =>
        bodyRef.current?.querySelector<HTMLElement>(`[data-enlarge="${CSS.escape(last)}"]`)?.focus(),
      );
    }
  }

  const progress = listing?.status === "listing" ? t.pikpak.listing(listing.foldersDone, listing.foldersFound) : "";
  const throttled = useThrottled(progress, 1000);
  // Only the counting is held back; the line goes as soon as the listing ends.
  const listingText = progress === "" ? "" : throttled;
  const title = listing?.title ?? t.pikpak.defaultName;
  const summary =
    files.length === 0
      ? ""
      : [
          allCounts.video > 0 ? t.pikpak.videoCount(allCounts.video) : null,
          allCounts.image > 0 ? t.pikpak.imageCount(allCounts.image) : null,
          allCounts.other > 0 ? t.pikpak.otherCount(allCounts.other) : null,
          formatByteSize(totalSize(files)),
        ]
          .filter(Boolean)
          .join(" · ");
  const kindLabel: Record<KindFilter, string> = {
    video: t.pikpak.videos,
    image: t.pikpak.images,
    other: t.pikpak.others,
    all: t.pikpak.all,
  };
  const baseDir = session.destDir ?? settings?.downloadDir ?? "";
  const separator = baseDir.includes("\\") ? "\\" : "/";
  // The folders the share gets below the chosen one.
  const below = (listing?.saveFolder ?? []).map((folder) => `${separator}${folder}`).join("");
  const destination = `${baseDir.endsWith(separator) ? baseDir.slice(0, -1) : baseDir}${below}`;

  return (
    <dialog
      ref={dialogRef}
      tabIndex={-1}
      aria-modal="true"
      aria-labelledby={titleId}
      className={styles.picker}
      data-menu-bounds
      onKeyDown={handleKeyDown}
      onClose={(e) => {
        if (e.target === dialogRef.current) closeShare();
      }}
      // Only a press that both starts and ends on the backdrop closes: a drag that leaves
      // the box must not throw the selection away.
      onMouseDown={(e: MouseEvent<HTMLDialogElement>) => {
        pressedBackdrop.current = e.target === dialogRef.current;
      }}
      onClick={(e: MouseEvent<HTMLDialogElement>) => {
        if (e.target === dialogRef.current && pressedBackdrop.current) close();
      }}
    >
      <header className={styles.header}>
        <div className={styles.heading}>
          <h2 id={titleId} className={styles.title} title={title}>
            {title}
          </h2>
          <p className={styles.summary}>
            {summary && <span>{summary}</span>}
            <span aria-live="polite">{listingText}</span>
          </p>
        </div>
        <IconButton label={t.common.close} onClick={close}>
          <X size={18} aria-hidden />
        </IconButton>
      </header>

      {phase === "files" && (
        <>
          <div className={styles.toolbar}>
            <label className={styles.search}>
              <Search size={15} aria-hidden />
              <input
                type="search"
                value={query}
                placeholder={t.pikpak.search}
                aria-label={t.pikpak.search}
                onChange={(e) => setQuery(e.target.value)}
              />
            </label>
            <div className={styles.segmented} role="radiogroup" aria-label={t.pikpak.kindFilter}>
              {KINDS.filter((value) => value === "all" || counts[value] > 0).map((value) => (
                <label key={value} className={styles.segment}>
                  <input type="radio" name={kindName} checked={kind === value} onChange={() => setKindChoice(value)} />
                  <span>
                    {kindLabel[value]}
                    <span className={styles.count}>{counts[value]}</span>
                  </span>
                </label>
              ))}
            </div>
            <div className={`${styles.segmented} ${styles.views}`} role="radiogroup" aria-label={t.pikpak.viewSwitch}>
              {(["grid", "list"] as const).map((value) => {
                const label = value === "grid" ? t.pikpak.viewPictures : t.pikpak.viewList;
                return (
                  <label key={value} className={styles.segment} title={label}>
                    <input
                      type="radio"
                      name={viewName}
                      aria-label={label}
                      checked={view === value}
                      onChange={() => chooseView(value)}
                    />
                    <span>{value === "grid" ? <LayoutGrid size={16} aria-hidden /> : <List size={16} aria-hidden />}</span>
                  </label>
                );
              })}
            </div>
          </div>

          {account && !account.signedIn && (
            <Notice>
              <span>{t.pikpak.loginNotice}</span>
              <button type="button" className={styles.textButton} onClick={() => onLogin(chosen.map((file) => file.id))}>
                {t.pikpak.loginButton}
              </button>
            </Notice>
          )}
          {focusFolderId !== null && (
            <Notice>
              <span>{t.pikpak.focusedFolder}</span>
              <button type="button" className={styles.textButton} onClick={showWholeShare}>
                {t.pikpak.showWholeShare}
              </button>
            </Notice>
          )}
          {problem && (
            <Notice role="status">
              <TriangleAlert size={15} aria-hidden className={styles.warning} />
              <span className={styles.warning}>{t.pikpak.partial}</span>
              <button type="button" className={styles.textButton} onClick={() => reopen()}>
                {t.pikpak.tryAgain}
              </button>
            </Notice>
          )}
        </>
      )}

      {phase === "files" && shown.length > 0 && (
        <div className={styles.selectAllRow}>
          <SelectHead
            label={groups.length > 1 ? t.pikpak.selectAllFolders : t.pikpak.selectAll}
            count={shown.length}
            chosen={chosenShown}
            size={shownSize}
            onSelect={(checked) => setMany(shown.map((file) => file.id), checked)}
          />
        </div>
      )}

      <div className={styles.body} ref={bodyRef}>
        {phase === "files" &&
          (shown.length > 0 ? (
            <PikPakFiles
              groups={groups}
              view={view}
              selected={selected}
              onToggle={toggle}
              onSelectMany={setMany}
              onEnlarge={enlarge}
            />
          ) : (
            <div className={styles.message}>
              <p className={styles.messageTitle}>{t.pikpak.noMatch}</p>
              <button
                type="button"
                className={styles.secondary}
                onClick={() => {
                  setQuery("");
                  setKindChoice("all");
                  dialogRef.current?.focus();
                }}
              >
                {t.pikpak.clearFilter}
              </button>
            </div>
          ))}

        {phase === "opening" && (
          <div className={styles.skeleton} role="status" aria-label={t.pikpak.loading}>
            {Array.from({ length: 10 }, (_, index) => (
              <div key={index} className={styles.skeletonCard} aria-hidden>
                <span />
                <span />
                <span />
              </div>
            ))}
          </div>
        )}

        {phase === "passCode" && (
          <form className={styles.message} onSubmit={submitPassCode}>
            <label htmlFor={passCodeId} className={styles.messageTitle}>
              {t.pikpak.passCodeLabel}
            </label>
            <div className={styles.passCodeRow}>
              <input
                id={passCodeId}
                ref={passCodeRef}
                type="password"
                className={styles.passCode}
                value={passCode}
                autoComplete="off"
                aria-invalid={problem?.kind === "passCodeWrong" || undefined}
                onChange={(e) => setPassCode(e.target.value)}
              />
              <button type="submit" className={styles.primary} disabled={passCode === "" || opening}>
                {t.pikpak.passCodeOpen}
              </button>
            </div>
            <p className={styles.fieldError} role="alert">
              {problem?.kind === "passCodeWrong" && !opening ? t.pikpak.passCodeWrong : ""}
            </p>
          </form>
        )}

        {(phase === "unavailable" || phase === "network" || phase === "other" || phase === "empty") && (
          <div className={styles.message} role="status">
            <p className={styles.messageTitle}>
              {phase === "unavailable"
                ? t.pikpak.unavailableTitle
                : phase === "network"
                  ? t.pikpak.networkTitle
                  : phase === "other"
                    ? t.pikpak.otherTitle
                    : listing?.folderOnly
                      ? t.pikpak.emptyFolder
                      : t.pikpak.emptyShare}
            </p>
            {phase === "unavailable" && <p className={styles.messageBody}>{t.pikpak.unavailableBody}</p>}
            {phase === "other" && <p className={styles.messageBody}>{problem?.message ?? session.error}</p>}
            {(phase === "network" || phase === "other") && (
              <button type="button" className={styles.secondary} onClick={() => reopen()}>
                {t.pikpak.tryAgain}
              </button>
            )}
            {phase === "empty" && listing?.folderOnly && (
              <button type="button" className={styles.secondary} onClick={showWholeShare}>
                {t.pikpak.showWholeShare}
              </button>
            )}
          </div>
        )}
      </div>

      {files.length > 0 && (
        <footer className={styles.footer}>
          <div className={styles.totals}>
            <div className={styles.total} aria-live="polite">
              {t.pikpak.selected(chosen.length, chosen.length > 0 ? formatByteSize(totalSize(chosen)) : null)}
              {hidden > 0 && <span className={styles.hiddenCount}>{t.pikpak.selectedHidden(hidden)}</span>}
            </div>
            <div className={styles.destination}>
              <FolderMenu value={session.destDir} onChange={chooseDestDir} />
              <span className={styles.path} title={destination} aria-label={`${t.pikpak.destination} ${destination}`}>
                {below}
              </span>
            </div>
            {queueError && (
              <p role="alert" className={styles.fieldError}>
                {queueError}
              </p>
            )}
          </div>
          <div className={styles.actions}>
            <button
              type="button"
              className={styles.ghost}
              disabled={chosenShown === 0}
              onClick={() => setMany(shown.map((file) => file.id), false)}
            >
              {t.common.clearSelection}
            </button>
            <button
              type="button"
              className={styles.primary}
              disabled={chosen.length === 0 || busy}
              onClick={() => void queue()}
            >
              {t.pikpak.download(chosen.length)}
            </button>
          </div>
        </footer>
      )}

      {enlargedFile && (
        <PikPakPreview
          file={enlargedFile}
          checked={selected.has(enlargedFile.id)}
          hasPrevious={enlargedIndex > 0}
          hasNext={enlargedIndex < shown.length - 1}
          onStep={step}
          onToggle={toggle}
          onClose={closeEnlarged}
        />
      )}
    </dialog>
  );
}

/** One quiet line between the toolbar and the files. */
function Notice({ children, role }: { children: ReactNode; role?: "status" }) {
  return (
    <div className={styles.notice} role={role}>
      {children}
    </div>
  );
}
