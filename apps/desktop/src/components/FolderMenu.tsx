// The 保存先 control next to an add button: a menu button with the folder used when nothing is
// chosen, the recently used folders and "choose another folder". What is chosen holds for what
// is added there and never changes the download folder, which is set in Settings.
// WAI-ARIA menu button: Enter / Space / ArrowDown open it on the checked item, ArrowUp
// opens it on the last item, ArrowUp / ArrowDown / Home / End move, Escape closes and
// returns to the button, Tab and an outside click close.
// The menu is a popover in the top layer, placed by the button within the nearest
// [data-menu-bounds]: the browser's tray and the share picker would clip it otherwise, and it
// must not reach over the browser's page, which is drawn above everything of this document.
import { Check, ChevronDown } from "lucide-react";
import { useEffect, useId, useLayoutEffect, useRef, useState, type KeyboardEvent } from "react";
import { useT } from "../i18n/I18nContext";
import { ipc } from "../ipc";
import { shortenPath } from "../lib/format";
import { useSettings } from "../state/SettingsContext";
import urlStyles from "./UrlBar.module.css";
import styles from "./FolderMenu.module.css";

const MENU_WIDTH = 440;
const EDGE = 8;
const GAP = 6;

interface FolderMenuProps {
  /** The folder chosen for what is added here; null uses the default one. */
  value: string | null;
  onChange: (path: string | null) => void;
  /** The collect method's own folder, which is then the default one instead of the download folder. */
  methodDir?: string | null;
  /** As wide as its container. */
  wide?: boolean;
}

export function FolderMenu({ value, onChange, methodDir = null, wide = false }: FolderMenuProps) {
  const t = useT();
  const { settings, rememberDir } = useSettings();
  const [open, setOpen] = useState(false);
  const [error, setError] = useState(false);
  const wrapRef = useRef<HTMLDivElement>(null);
  const buttonRef = useRef<HTMLButtonElement>(null);
  const popoverRef = useRef<HTMLDivElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const headingId = useId();
  const menuId = useId();
  const focusTarget = useRef<"checked" | "last">("checked");

  const downloadDir = settings?.downloadDir ?? "";
  const defaultDir = methodDir ?? downloadDir;
  const shown = value ?? defaultDir;
  // The one in use is always listed, also when it has dropped out of the recent ones.
  const folders = [...new Set([value, methodDir === null ? null : downloadDir, ...(settings?.recentDownloadDirs ?? [])])]
    .filter((path): path is string => Boolean(path) && path !== defaultDir);

  function items(): HTMLButtonElement[] {
    return Array.from(menuRef.current?.querySelectorAll<HTMLButtonElement>("[role^='menuitem']") ?? []);
  }

  function close(returnFocus: boolean) {
    setOpen(false);
    if (returnFocus) buttonRef.current?.focus();
  }

  useLayoutEffect(() => {
    const button = buttonRef.current;
    const popover = popoverRef.current;
    if (!open || !button || !popover) return;
    const bounds = button.closest("[data-menu-bounds]")?.getBoundingClientRect();
    const left = Math.max(bounds?.left ?? 0, 0) + EDGE;
    const right = Math.min(bounds?.right ?? window.innerWidth, window.innerWidth) - EDGE;
    const at = button.getBoundingClientRect();
    const width = Math.min(MENU_WIDTH, right - left);
    popover.style.width = `${width}px`;
    popover.style.left = `${Math.min(Math.max(at.right - width, left), right - width)}px`;
    popover.showPopover?.();
    const below = window.innerHeight - at.bottom - GAP - EDGE;
    const above = at.top - GAP - EDGE;
    const up = popover.scrollHeight > below && above > below;
    popover.style.maxHeight = `${up ? above : below}px`;
    popover.style.top = up ? "auto" : `${at.bottom + GAP}px`;
    popover.style.bottom = up ? `${window.innerHeight - at.top + GAP}px` : "auto";
  }, [open]);

  useEffect(() => {
    if (!open) return undefined;
    const list = items();
    const target =
      focusTarget.current === "last"
        ? list[list.length - 1]
        : (list.find((el) => el.getAttribute("aria-checked") === "true") ?? list[0]);
    target?.focus();
    focusTarget.current = "checked";

    function onPointerDown(e: MouseEvent) {
      if (!wrapRef.current?.contains(e.target as Node)) setOpen(false);
    }
    // It is placed once: when what it hangs on moves, it goes.
    function onMove(e: Event) {
      if (!(e.target instanceof Node && popoverRef.current?.contains(e.target))) setOpen(false);
    }
    document.addEventListener("mousedown", onPointerDown);
    window.addEventListener("resize", onMove);
    window.addEventListener("scroll", onMove, true);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      window.removeEventListener("resize", onMove);
      window.removeEventListener("scroll", onMove, true);
    };
  }, [open]);

  async function pickOther() {
    setError(false);
    try {
      const picked = await ipc.call("pick_folder", {});
      if (picked === null) return;
      if (picked !== downloadDir) rememberDir(picked);
      onChange(picked === defaultDir ? null : picked);
    } catch {
      setError(true);
    }
  }

  function onButtonKeyDown(e: KeyboardEvent<HTMLButtonElement>) {
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      focusTarget.current = e.key === "ArrowUp" ? "last" : "checked";
      setOpen(true);
    }
  }

  function onMenuKeyDown(e: KeyboardEvent<HTMLDivElement>) {
    const list = items();
    const index = list.indexOf(document.activeElement as HTMLButtonElement);
    let next: number | null = null;
    if (e.key === "ArrowDown") next = (index + 1) % list.length;
    else if (e.key === "ArrowUp") next = (index - 1 + list.length) % list.length;
    else if (e.key === "Home") next = 0;
    else if (e.key === "End") next = list.length - 1;
    else if (e.key === "Escape") {
      // Only the menu closes, not a dialog it is in.
      e.preventDefault();
      e.stopPropagation();
      close(true);
      return;
    } else if (e.key === "Tab") {
      // Leave from the button, so Tab / Shift+Tab continue from where the control sits
      // in the page rather than from a menu item that is about to disappear.
      close(true);
      return;
    }
    if (next !== null) {
      e.preventDefault();
      list[next]?.focus();
    }
  }

  function item(path: string, label: string, choice: string | null) {
    const checked = value === choice;
    return (
      <button
        key={path}
        type="button"
        role="menuitemradio"
        aria-checked={checked}
        tabIndex={-1}
        className={styles.item}
        title={path}
        onClick={() => {
          close(true);
          if (choice !== null) rememberDir(choice);
          onChange(choice);
        }}
      >
        <span className={styles.mark}>{checked && <Check size={16} aria-hidden />}</span>
        <span className={styles.path}>{label}</span>
      </button>
    );
  }

  return (
    <div className={styles.wrap} data-wide={wide || undefined} ref={wrapRef}>
      <button
        ref={buttonRef}
        type="button"
        className={`${urlStyles.folderButton} ${styles.button}`}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-controls={open ? menuId : undefined}
        title={shown}
        aria-label={`${t.urlbar.folderLabel} ${shown}`}
        onClick={() => setOpen((v) => !v)}
        onKeyDown={onButtonKeyDown}
      >
        <span className={urlStyles.selectLabel}>{t.urlbar.folderLabel}</span>
        <span className={`${urlStyles.folderPath} ${styles.current}`} data-chosen={value !== null || undefined}>
          {shortenPath(shown)}
        </span>
        <ChevronDown size={16} aria-hidden className={urlStyles.selectChevron} />
      </button>
      {error && (
        <p role="alert" className={styles.error}>
          {t.urlbar.folderPickFailed}
        </p>
      )}

      {open && (
        <div ref={popoverRef} popover="manual" className={styles.popover}>
          <div id={headingId} className={styles.heading}>
            {t.urlbar.folderMenuHeading}
          </div>
          <div id={menuId} role="menu" aria-labelledby={headingId} ref={menuRef} onKeyDown={onMenuKeyDown}>
            {item(
              defaultDir,
              methodDir === null
                ? t.sources.optionsFolderDefault(shortenPath(defaultDir))
                : t.urlbar.folderOfMethod(shortenPath(defaultDir)),
              null,
            )}
            {folders.map((path) => item(path, shortenPath(path), path))}
            <div role="separator" className={styles.separator} />
            <button
              type="button"
              role="menuitem"
              tabIndex={-1}
              className={styles.item}
              onClick={() => {
                close(true);
                void pickOther();
              }}
            >
              <span className={styles.mark} />
              <span className={styles.path}>{t.urlbar.folderMenuOther}</span>
            </button>
          </div>
        </div>
      )}
    </div>
  );
}
