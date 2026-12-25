// Settings > PikPak: how many files and connections at once, what happens to the copy in the
// user's own drive, and the app's PikPak accounts.
import { useId } from "react";
import type { PikPakOwnCopies, PikPakSettings } from "../ipc/contract";
import { useT } from "../i18n/I18nContext";
import { usePikPak } from "../state/PikPakContext";
import { useSettings } from "../state/SettingsContext";
import { PikPakAccounts } from "./PikPakAccounts";
import styles from "./SettingsView.module.css";

const PARALLEL_FILES = [1, 2, 3, 4, 5];
const CONNECTIONS = [1, 2, 3, 4, 5, 6, 7, 8];
const OWN_COPIES: PikPakOwnCopies[] = ["keep", "trash", "delete"];
/** All PikPak downloads together never open more than this. */
const MAX_CONNECTIONS = 16;

interface PikPakSectionProps {
  onLogin: (accountId?: number) => void;
  onAddAccount: () => Promise<void>;
}

export function PikPakSection({ onLogin, onAddAccount }: PikPakSectionProps) {
  const t = useT();
  const filesId = useId();
  const connectionsId = useId();
  const connectionsNoteId = useId();
  const copiesId = useId();
  const copiesNoteId = useId();
  const { settings, updateSettings } = useSettings();
  const { account } = usePikPak();
  if (!settings) return null;

  const pikpak = settings.pikpak;
  const change = (patch: Partial<PikPakSettings>) => updateSettings({ pikpak: { ...pikpak, ...patch } });
  const text = t.pikpak.settings;

  return (
    <div className={styles.sectionBody}>
      <div className={styles.field}>
        <label htmlFor={filesId} className={styles.fieldLabel}>
          {text.parallelFiles}
        </label>
        <select
          id={filesId}
          className={styles.select}
          value={pikpak.parallelFiles}
          onChange={(e) => change({ parallelFiles: Number(e.target.value) })}
        >
          {PARALLEL_FILES.map((n) => (
            <option key={n} value={n}>
              {n}
            </option>
          ))}
        </select>
      </div>

      <div className={styles.field}>
        <label htmlFor={connectionsId} className={styles.fieldLabel}>
          {text.connectionsPerFile}
        </label>
        <select
          id={connectionsId}
          className={styles.select}
          value={pikpak.connectionsPerFile}
          aria-describedby={connectionsNoteId}
          onChange={(e) => change({ connectionsPerFile: Number(e.target.value) })}
        >
          {CONNECTIONS.map((n) => (
            <option key={n} value={n}>
              {n}
            </option>
          ))}
        </select>
        <p id={connectionsNoteId} className={styles.note}>
          {text.connectionsNote(Math.min(pikpak.parallelFiles * pikpak.connectionsPerFile, MAX_CONNECTIONS))}
        </p>
      </div>

      <div className={styles.field}>
        <label htmlFor={copiesId} className={styles.fieldLabel}>
          {text.ownCopies}
        </label>
        <select
          id={copiesId}
          className={styles.select}
          value={pikpak.ownCopies}
          aria-describedby={copiesNoteId}
          onChange={(e) => change({ ownCopies: e.target.value as PikPakOwnCopies })}
        >
          {OWN_COPIES.map((value) => (
            <option key={value} value={value}>
              {text.ownCopiesOptions[value]}
            </option>
          ))}
        </select>
        <p id={copiesNoteId} className={styles.note}>
          {text.ownCopiesNote}
        </p>
      </div>

      {account && <PikPakAccounts account={account} onLogin={onLogin} onAdd={onAddAccount} />}
    </div>
  );
}
