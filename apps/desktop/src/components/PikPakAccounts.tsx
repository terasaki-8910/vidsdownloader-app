// The PikPak accounts in Settings > PikPak, in the order downloads use them: what each has
// left, and logging in, moving, renaming, logging out and removing. They are the accounts
// of the built-in PikPak site, so labels come from the site and the order and logins from
// the app's PikPak state.
import { ChevronDown, ChevronUp } from "lucide-react";
import { useEffect, useId, useLayoutEffect, useRef, useState, type KeyboardEvent } from "react";
import { ipc } from "../ipc";
import type { Account, PikPakAccount, PikPakQuota } from "../ipc/contract";
import { useT } from "../i18n/I18nContext";
import { nextFrame } from "../lib/frame";
import { quotaLine } from "../lib/pikpak";
import { PIKPAK_DOMAIN } from "../lib/sites";
import { errorMessage } from "../lib/url";
import { usePikPak } from "../state/PikPakContext";
import { useSites } from "../state/SitesContext";
import { ConfirmDialog } from "./ConfirmDialog";
import { IconButton } from "./IconButton";
import renameStyles from "./RenameField.module.css";
import { RowMenu, type MenuEntry, type RowMenuHandle } from "./RowMenu";
import settingsStyles from "./SettingsView.module.css";
import sitesStyles from "./SitesSection.module.css";
import styles from "./PikPakAccounts.module.css";

interface Row {
  account: Account;
  label: string;
  signedIn: boolean;
  current: boolean;
}

/** Where the focus goes once the list has changed under it. */
type PendingFocus = { kind: "move"; id: number; up: boolean } | { kind: "remove"; id: number; index: number };

/**
 * What each signed-in account has left, asked when the list opens and when an account
 * becomes signed in. An account that could not be asked has no entry.
 */
function useQuotas(signedInIds: number[]): Record<number, PikPakQuota> {
  const [quotas, setQuotas] = useState<Record<number, PikPakQuota>>({});
  // The newest question of each account: an answer to an older one is dropped.
  const asked = useRef(new Map<number, symbol>());
  const key = [...signedInIds].sort((a, b) => a - b).join(",");

  useEffect(() => {
    const ids = new Set(key === "" ? [] : key.split(",").map(Number));
    for (const id of [...asked.current.keys()]) {
      if (ids.has(id)) continue;
      asked.current.delete(id);
      setQuotas(({ [id]: _, ...rest }) => rest);
    }
    for (const id of ids) {
      if (asked.current.has(id)) continue;
      const question = Symbol();
      asked.current.set(id, question);
      ipc.call("pikpak_quota", { accountId: id }).then(
        (quota) => {
          if (asked.current.get(id) === question) setQuotas((previous) => ({ ...previous, [id]: quota }));
        },
        () => {},
      );
    }
  }, [key]);

  return quotas;
}

export function PikPakAccounts({
  account,
  onLogin,
}: {
  account: PikPakAccount;
  onLogin: (accountId?: number) => void;
}) {
  const t = useT();
  const headingId = useId();
  const { sites } = useSites();
  const { signOut } = usePikPak();
  const [confirming, setConfirming] = useState<number | null>(null);
  const [error, setError] = useState<string | null>(null);
  const adding = useRef(false);
  const pendingFocus = useRef<PendingFocus | null>(null);
  const arrows = useRef(new Map<string, HTMLButtonElement>());
  const menus = useRef(new Map<number, RowMenuHandle>());
  const text = t.pikpak.settings;

  const site = sites.find((candidate) => candidate.domains.includes(PIKPAK_DOMAIN));
  const siteAccounts = site?.accounts ?? [];
  // The order of use; an account the PikPak state does not list yet goes at the end.
  const ordered = [
    ...account.accounts.flatMap((state) => {
      const found = siteAccounts.find((candidate) => candidate.id === state.id);
      return found ? [{ account: found, signedIn: state.signedIn, current: state.current }] : [];
    }),
    ...siteAccounts
      .filter((candidate) => !account.accounts.some((state) => state.id === candidate.id))
      .map((found) => ({ account: found, signedIn: false, current: false })),
  ];
  const rows: Row[] = ordered.map((row, index) => ({
    ...row,
    label: row.account.label || t.sites.accountName(index + 1),
  }));
  const signedInIds = rows.filter((row) => row.signedIn).map((row) => row.account.id);
  const quotas = useQuotas(signedInIds);
  const order = rows.map((row) => row.account.id).join(",");

  // A moved row's node is re-inserted, which drops the focus it held; a removed row takes
  // its own with it.
  useLayoutEffect(() => {
    const pending = pendingFocus.current;
    if (!pending) return;
    if (pending.kind === "move") {
      pendingFocus.current = null;
      const own = arrows.current.get(`${pending.id}:${pending.up ? "up" : "down"}`);
      const other = arrows.current.get(`${pending.id}:${pending.up ? "down" : "up"}`);
      (own && !own.disabled ? own : other)?.focus();
    } else if (!rows.some((row) => row.account.id === pending.id)) {
      pendingFocus.current = null;
      const next = rows[Math.min(pending.index, rows.length - 1)];
      if (next) menus.current.get(next.account.id)?.focus();
    }
  }, [order]);

  async function run(action: () => Promise<unknown>): Promise<boolean> {
    setError(null);
    try {
      await action();
      return true;
    } catch (e) {
      setError(t.sites.failed(errorMessage(e)));
      return false;
    }
  }

  async function add() {
    if (!site || adding.current) return;
    adding.current = true;
    const used = new Set(site.accounts.map((candidate) => candidate.label));
    let n = site.accounts.length + 1;
    while (used.has(t.sites.accountName(n))) n += 1;
    await run(async () => {
      const added = await ipc.call("account_add", { siteId: site.id, label: t.sites.accountName(n) });
      onLogin(added.id);
    });
    adding.current = false;
  }

  async function move(id: number, up: boolean) {
    pendingFocus.current = { kind: "move", id, up };
    if (!(await run(() => ipc.call("pikpak_account_move", { accountId: id, up })))) pendingFocus.current = null;
  }

  async function remove(id: number) {
    setConfirming(null);
    pendingFocus.current = { kind: "remove", id, index: rows.findIndex((row) => row.account.id === id) };
    if (!(await run(() => ipc.call("account_remove", { accountId: id })))) {
      pendingFocus.current = null;
      menus.current.get(id)?.focus();
    }
  }

  function cancelRemove(id: number) {
    setConfirming(null);
    void nextFrame().then(() => menus.current.get(id)?.focus());
  }

  function arrowRef(key: string) {
    return (button: HTMLButtonElement | null) => {
      if (button) arrows.current.set(key, button);
      else arrows.current.delete(key);
    };
  }

  const toConfirm = rows.find((row) => row.account.id === confirming);

  return (
    <div className={settingsStyles.field}>
      <div id={headingId} className={settingsStyles.fieldLabel}>
        {text.account}
      </div>

      {rows.length === 0 ? (
        // No PikPak site yet: the login adds it.
        <div className={settingsStyles.accountLine}>
          <span>{text.signedOut}</span>
          <button type="button" className={settingsStyles.secondaryButton} onClick={() => onLogin()}>
            {t.common.login}
          </button>
        </div>
      ) : (
        <ul className={styles.list} aria-labelledby={headingId}>
          {rows.map((row, index) => (
            <AccountRow
              key={row.account.id}
              row={row}
              status={accountStatusLine(row, quotas[row.account.id])}
              markCurrent={row.current && signedInIds.length > 1}
              position={rows.length > 1 ? { first: index === 0, last: index === rows.length - 1 } : null}
              menuRef={(menu) => {
                if (menu) menus.current.set(row.account.id, menu);
                else menus.current.delete(row.account.id);
              }}
              upRef={arrowRef(`${row.account.id}:up`)}
              downRef={arrowRef(`${row.account.id}:down`)}
              onLogin={() => onLogin(row.account.id)}
              onMove={(up) => void move(row.account.id, up)}
              onRename={(label) => run(() => ipc.call("account_rename", { accountId: row.account.id, label }))}
              onSignOut={() => void run(() => signOut(row.account.id))}
              onRemove={() => setConfirming(row.account.id)}
              focusMenu={() => void nextFrame().then(() => menus.current.get(row.account.id)?.focus())}
            />
          ))}
        </ul>
      )}

      {site && (
        <button type="button" className={`${settingsStyles.secondaryButton} ${styles.add}`} onClick={() => void add()}>
          {t.sites.addAccount}
        </button>
      )}
      <p className={settingsStyles.note}>{text.orderNote}</p>
      {error && (
        <p role="alert" className={styles.error}>
          {error}
        </p>
      )}

      {toConfirm && (
        <ConfirmDialog
          title={text.removeTitle(toConfirm.label)}
          body={text.removeBody}
          cancelLabel={t.common.dialogCancel}
          confirmLabel={t.common.delete}
          onCancel={() => cancelRemove(toConfirm.account.id)}
          onConfirm={() => void remove(toConfirm.account.id)}
        />
      )}
    </div>
  );

  function accountStatusLine(row: Row, quota: PikPakQuota | undefined): string {
    if (!row.signedIn) return text.signedOut;
    return (quota && quotaLine(quota, t)) || text.signedIn;
  }
}

interface AccountRowProps {
  row: Row;
  status: string;
  markCurrent: boolean;
  /** Null when there is nothing to reorder. */
  position: { first: boolean; last: boolean } | null;
  menuRef: (menu: RowMenuHandle | null) => void;
  upRef: (button: HTMLButtonElement | null) => void;
  downRef: (button: HTMLButtonElement | null) => void;
  onLogin: () => void;
  onMove: (up: boolean) => void;
  onRename: (label: string) => Promise<boolean>;
  onSignOut: () => void;
  onRemove: () => void;
  focusMenu: () => void;
}

/** One account. The controls stay at the right end of the first line, however tall the row is. */
function AccountRow({
  row,
  status,
  markCurrent,
  position,
  menuRef,
  upRef,
  downRef,
  onLogin,
  onMove,
  onRename,
  onSignOut,
  onRemove,
  focusMenu,
}: AccountRowProps) {
  const t = useT();
  const labelId = useId();
  const inputRef = useRef<HTMLInputElement>(null);
  const [renaming, setRenaming] = useState(false);
  const [draft, setDraft] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const text = t.pikpak.settings;
  const { label, signedIn } = row;

  useEffect(() => {
    if (!renaming) return;
    inputRef.current?.focus();
    inputRef.current?.select();
  }, [renaming]);

  function startRename() {
    setError(null);
    setDraft(label);
    setRenaming(true);
  }

  function stopRename(returnFocus: boolean) {
    setRenaming(false);
    setError(null);
    if (returnFocus) focusMenu();
  }

  async function submitRename() {
    if (busy) return;
    const name = draft.trim();
    if (!name) {
      setError(t.library.nameEmpty);
      return;
    }
    if (name === label) {
      stopRename(true);
      return;
    }
    setBusy(true);
    // A failure is shown under the list; the field closes either way.
    await onRename(name);
    setBusy(false);
    stopRename(true);
  }

  function onRenameKeyDown(e: KeyboardEvent<HTMLInputElement>) {
    // Enter / Escape belong to the IME while it converts.
    if (e.nativeEvent.isComposing || e.keyCode === 229) return;
    if (e.key === "Enter") {
      e.preventDefault();
      void submitRename();
    } else if (e.key === "Escape") {
      e.preventDefault();
      if (!busy) stopRename(true);
    }
  }

  const entries: MenuEntry[] = [{ kind: "item", label: t.library.rename, onSelect: startRename }];
  if (signedIn) entries.push({ kind: "item", label: t.common.logout, onSelect: onSignOut });
  if (position) {
    entries.push({ kind: "separator" }, { kind: "item", label: t.common.delete, danger: true, onSelect: onRemove });
  }

  return (
    <li className={styles.row} aria-busy={busy}>
      {renaming ? (
        <div className={styles.rename}>
          <input
            ref={inputRef}
            type="text"
            className={renameStyles.input}
            value={draft}
            readOnly={busy}
            spellCheck={false}
            autoComplete="off"
            aria-label={t.library.newName}
            aria-invalid={error !== null}
            onChange={(e) => {
              setDraft(e.target.value);
              setError(null);
            }}
            onKeyDown={onRenameKeyDown}
            onBlur={() => {
              if (!busy) stopRename(false);
            }}
          />
        </div>
      ) : (
        <div className={styles.name}>
          <span id={labelId}>{label}</span>
          {markCurrent && <span className={styles.inUse}>{text.inUse}</span>}
        </div>
      )}
      <div className={styles.controls}>
        {!signedIn && (
          <button
            type="button"
            className={`${sitesStyles.secondary} ${styles.login}`}
            aria-describedby={renaming ? undefined : labelId}
            onClick={onLogin}
          >
            {t.common.login}
          </button>
        )}
        {position && (
          <>
            <IconButton ref={upRef} label={text.moveUp(label)} disabled={position.first} onClick={() => onMove(true)}>
              <ChevronUp size={16} aria-hidden />
            </IconButton>
            <IconButton ref={downRef} label={text.moveDown(label)} disabled={position.last} onClick={() => onMove(false)}>
              <ChevronDown size={16} aria-hidden />
            </IconButton>
          </>
        )}
        <RowMenu
          ref={menuRef}
          label={text.accountMenu(label)}
          entries={entries}
          disabled={busy}
          buttonTabIndex={0}
          onReturnFocus={focusMenu}
        />
      </div>
      <p className={styles.status}>{status}</p>
      {error && (
        <p role="alert" className={`${styles.status} ${styles.error}`}>
          {error}
        </p>
      )}
    </li>
  );
}
