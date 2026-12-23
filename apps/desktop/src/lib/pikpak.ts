// PikPak share links, and what the share picker does with a listing's files: the kinds it
// filters by, the title search, the grouping by folder and the totals.
import type { PikPakFile, PikPakFileKind, PikPakQuota } from "../ipc/contract";
import type { Translations } from "../i18n/types";
import { formatByteSize, joinMeta } from "./format";

const QUOTA_UNITS = ["B", "KB", "MB", "GB", "TB"];

/** The unit a quota amount reads best in (an index into QUOTA_UNITS); zero reads in GB. */
function quotaUnit(bytes: number): number {
  if (bytes === 0) return 3;
  return Math.max(0, Math.min(QUOTA_UNITS.length - 1, Math.floor(Math.log(bytes) / Math.log(1024))));
}

/** A round amount without its ".0": "20 GB", "6 GB". */
function quotaNumber(bytes: number, unit: number): string {
  return (bytes / 1024 ** unit).toFixed(1).replace(/\.0$/, "");
}

function quotaAmount(bytes: number): string {
  if (bytes > 0 && bytes < 1024 ** 3) return formatByteSize(bytes);
  return `${quotaNumber(bytes, quotaUnit(bytes))} ${QUOTA_UNITS[quotaUnit(bytes)]}`;
}

/** An account's line in Settings > PikPak; "" when PikPak says nothing to show. */
export function quotaLine(quota: PikPakQuota, t: Translations): string {
  const text = t.pikpak.settings;
  const { downloadLeft, downloadLimit, daily, driveUsed, driveLimit } = quota;
  let download: string | null = null;
  if (downloadLeft !== null) {
    const amount =
      downloadLimit === null ? quotaAmount(downloadLeft) : text.leftOf(quotaAmount(downloadLeft), quotaAmount(downloadLimit));
    download = daily ? text.leftToday(amount) : text.leftThisMonth(amount);
  }
  let drive: string | null = null;
  if (driveUsed !== null) {
    if (driveLimit === null) drive = text.drive(quotaAmount(driveUsed));
    else {
      // "1.1 / 6 GB": what is used, in the unit of the drive's size.
      const unit = quotaUnit(driveLimit);
      // Less than 1 TB of a drive of several would round away, so it keeps its own unit.
      const own = driveUsed > 0 && unit === QUOTA_UNITS.indexOf("TB") && driveUsed < 1024 ** unit;
      const used = own ? quotaAmount(driveUsed) : quotaNumber(driveUsed, unit);
      drive = text.drive(`${used} / ${quotaAmount(driveLimit)}`);
    }
  }
  return joinMeta([download, drive]);
}

/** login_finish's error when the PikPak page shown holds no login. */
export const PIKPAK_LOGIN_MISSING = "pikpak-login-missing";
/** login_finish's error when another account of the list is the same PikPak user. */
export const PIKPAK_LOGIN_KNOWN = "pikpak-login-known";

const PIKPAK_HOSTS = ["mypikpak.com", "mypikpak.net"];

/** An http(s) URL of a PikPak share page: mypikpak.com or .net (or a subdomain), path /s/<id>. */
export function isPikPakShareUrl(url: string): boolean {
  let parsed: URL;
  try {
    parsed = new URL(url.trim());
  } catch {
    return false;
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return false;
  const host = parsed.hostname.toLowerCase();
  if (!PIKPAK_HOSTS.some((domain) => host === domain || host.endsWith(`.${domain}`))) return false;
  return /^\/s\/[^/]+/.test(parsed.pathname);
}

/** The kinds the picker filters by; audio and archives are "other". */
export type KindGroup = "video" | "image" | "other";
export type KindFilter = KindGroup | "all";

export function kindGroup(kind: PikPakFileKind): KindGroup {
  return kind === "video" || kind === "image" ? kind : "other";
}

export function countKinds(files: readonly PikPakFile[]): Record<KindFilter, number> {
  const counts = { video: 0, image: 0, other: 0, all: files.length };
  for (const file of files) counts[kindGroup(file.kind)]++;
  return counts;
}

export function totalSize(files: readonly PikPakFile[]): number {
  return files.reduce((sum, file) => sum + file.size, 0);
}

/** Case and width do not matter in the title search (NFKC folds full-width forms). */
export function normalizeText(text: string): string {
  return text.normalize("NFKC").toLowerCase();
}

// A share can hold thousands of files and the search runs on every key press.
const searchText = new WeakMap<PikPakFile, string>();

/** `query` is already normalized; the name and the folder path are searched. */
export function matchesQuery(file: PikPakFile, query: string): boolean {
  if (query === "") return true;
  let text = searchText.get(file);
  if (text === undefined) {
    text = normalizeText(`${file.folder.join("/")}/${file.name}`);
    searchText.set(file, text);
  }
  return text.includes(query);
}

export interface FolderGroup {
  key: string;
  /** Folder names from the share's root; empty for the files at the root. */
  path: string[];
  files: PikPakFile[];
}

/** Files by folder, in the order the share lists them; the root's own files come first. */
export function groupByFolder(files: readonly PikPakFile[]): FolderGroup[] {
  const groups = new Map<string, FolderGroup>();
  for (const file of files) {
    const key = file.folderIds.join("/");
    let group = groups.get(key);
    if (!group) {
      group = { key, path: file.folder, files: [] };
      groups.set(key, group);
    }
    group.files.push(file);
  }
  const list = [...groups.values()];
  return [...list.filter((group) => group.path.length === 0), ...list.filter((group) => group.path.length > 0)];
}
