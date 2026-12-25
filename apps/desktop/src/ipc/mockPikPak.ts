// The mock's PikPak shares: a made-up sample of 60 files in nested folders (and one of
// 3,000), listed folder by folder over about two seconds. The share's id in the URL picks
// the state (see #pikpak= in lib/debugHash.ts); a third path segment is the file or folder
// the URL points at, e.g. https://mypikpak.com/s/open/walk-night. "bare" there is a folder
// without files.
import type { Events, PikPakFile, PikPakFileKind, PikPakListing, PikPakProblem } from "./contract";
import { MOCK_PIKPAKS, type MockPikPak } from "../lib/debugHash";

/** The password of the "password" share. */
const PASS_CODE = "1234";

const MB = 1024 * 1024;

interface MockFolder {
  names: string[];
  ids: string[];
  files: PikPakFile[];
}

interface MockShare {
  title: string;
  folders: MockFolder[];
}

let pictures = 0;

function picture(): string {
  pictures += 1;
  return `/mock-assets/page-${(pictures % 6) + 1}.jpg`;
}

/** A folder and its files: names with [size in MB, seconds] for videos, [size in MB] otherwise. */
function folder(path: [id: string, name: string][], files: [name: string, mb: number, seconds?: number][]): MockFolder {
  const ids = path.map(([id]) => id);
  const names = path.map(([, name]) => name);
  return {
    ids,
    names,
    files: files.map(([name, mb, seconds], index) => {
      const extension = name.slice(name.lastIndexOf(".") + 1);
      const kind: PikPakFileKind =
        extension === "mp4"
          ? "video"
          : extension === "jpg"
            ? "image"
            : extension === "m4a"
              ? "audio"
              : extension === "zip"
                ? "archive"
                : "other";
      return {
        id: `${ids[ids.length - 1] ?? "root"}-${index + 1}`,
        name,
        folder: names,
        folderIds: ids,
        size: Math.round(mb * MB),
        kind,
        thumbnailUrl: kind === "video" || kind === "image" ? picture() : null,
        durationS: seconds ?? null,
        saved: false,
      };
    }),
  };
}

function day(prefix: string, days: string[], mb: number, seconds: number): [string, number, number][] {
  return days.map((date, index) => [`${prefix} ${date}.mp4`, mb + ((index * 137) % 420), seconds + ((index * 71) % 540)]);
}

function sampleShare(): MockShare {
  const walk: [string, string] = ["walk", "散歩"];
  const night: [string, string] = ["walk-night", "夜の散歩"];
  const cooking: [string, string] = ["cooking", "料理"];
  const photos: [string, string] = ["cooking-photos", "写真"];
  const trip: [string, string] = ["trip", "旅行"];
  const north: [string, string] = ["trip-north", "北海道"];
  const second: [string, string] = ["trip-north-2", "2日目"];
  const work: [string, string] = ["work", "作業の記録"];
  pictures = 0;

  const walkFiles = day(
    "散歩",
    ["2026-05-03", "2026-05-05", "2026-05-09", "2026-05-10", "2026-05-16", "2026-05-23", "2026-05-24", "2026-05-30", "2026-05-31"],
    240,
    512,
  );
  walkFiles.splice(5, 0, [
    "散歩 2026-05-17 川沿いの遊歩道を上流の水門まで歩いて、途中の橋の上から夕焼けと鉄道橋を通る電車を撮り、帰りは商店街を抜けて駅前まで戻った日の記録（手持ち撮影・編集なし）.mp4",
    1840,
    4125,
  ]);

  const folders: MockFolder[] = [
    folder([], [
      ["予告 2026-05-01.mp4", 96, 92],
      ["表紙.jpg", 3.2],
      ["はじめにお読みください.txt", 0.01],
    ]),
    folder([walk], walkFiles),
    folder([walk, night], day("夜の散歩", ["2026-06-02", "2026-06-06", "2026-06-13", "2026-06-20", "2026-06-27", "2026-07-04"], 310, 640)),
    folder([cooking], [
      ...day("朝ごはん", ["2026-04-04", "2026-04-11", "2026-04-18", "2026-04-25"], 180, 366),
      ...day("煮込み料理", ["2026-04-05", "2026-04-12", "2026-04-19", "2026-04-26"], 420, 905),
      ...day("お弁当", ["2026-05-07", "2026-05-14", "2026-05-21", "2026-05-28"], 150, 274),
    ]),
    folder(
      [cooking, photos],
      Array.from({ length: 8 }, (_, index): [string, number] => [`盛り付け ${String(index + 1).padStart(2, "0")}.jpg`, 2.4 + index * 0.3]),
    ),
    folder([trip, north], day("移動", ["小樽まで", "札幌市内", "函館の朝市", "富良野の畑", "帰りの列車", "港の夜"], 520, 720)),
    folder(
      [trip, north, second],
      day("2日目", ["朝", "市場", "坂道", "展望台", "路面電車", "昼ごはん", "灯台", "夕方"], 380, 210),
    ),
    folder([work], [
      ...day("作業", ["2026-03-02", "2026-03-09", "2026-03-16", "2026-03-23", "2026-03-30"], 610, 1860),
      ["写真の原本.zip", 1228],
      ["雨の音.m4a", 42, 1800],
    ]),
  ];
  // One without a preview picture, one the app has saved before.
  folders[2].files[1] = { ...folders[2].files[1], thumbnailUrl: null };
  folders[3].files[0] = { ...folders[3].files[0], saved: true };
  return { title: "週末の記録 2026", folders };
}

/** 3,000 files in 30 folders. */
function hugeShare(): MockShare {
  pictures = 0;
  const folders = Array.from({ length: 30 }, (_, index) => {
    const year: [string, string] = [`y${2023 + Math.floor(index / 10)}`, `${2023 + Math.floor(index / 10)}年`];
    const part: [string, string] = [`p${index}`, `${(index % 10) + 1}月`];
    return folder(
      [year, part],
      Array.from({ length: 100 }, (_, n): [string, number, number] => [
        `記録 ${year[0].slice(1)}-${String((index % 10) + 1).padStart(2, "0")} その${n + 1}.mp4`,
        40 + ((n * 37) % 700),
        45 + ((n * 53) % 1500),
      ]),
    );
  });
  return { title: "撮りためた記録（2023–2025）", folders };
}

interface OpenListing {
  title: string;
  files: PikPakFile[];
  timers: ReturnType<typeof setTimeout>[];
}

const listings = new Map<string, OpenListing>();
let nextToken = 1;
let networkFailed = false;
let partialFailed = false;

function problemOf(mode: MockPikPak, passCode: string | null): PikPakProblem | null {
  if (mode === "unavailable") return { kind: "unavailable", message: "share_status: EXPIRED" };
  if (mode === "network" && !networkFailed) {
    networkFailed = true;
    return { kind: "network", message: "connection timed out" };
  }
  if (mode === "password" && passCode !== PASS_CODE) {
    return passCode === null
      ? { kind: "passCodeRequired", message: "the share needs a password" }
      : { kind: "passCodeWrong", message: "wrong password" };
  }
  return null;
}

export function mockPikPakOpen(
  url: string,
  passCode: string | null,
  whole: boolean,
  emit: (event: Events["pikpak-listing"]) => void,
): PikPakListing {
  const token = `mock-share-${nextToken++}`;
  const [, , id = "", target = null] = new URL(url).pathname.split("/");
  const mode: MockPikPak = (MOCK_PIKPAKS as string[]).includes(id) ? (id as MockPikPak) : "open";
  const share = mode === "huge" ? hugeShare() : sampleShare();
  const problem = problemOf(mode, passCode);
  const base: PikPakListing = {
    token,
    title: null,
    status: "listing",
    foldersDone: 0,
    foldersFound: 1,
    problem: null,
    focusFileId: null,
    focusFolderId: null,
    folderOnly: false,
    saveFolder: ["PikPak"],
  };
  if (problem) return { ...base, status: "failed", problem };

  const open: OpenListing = { title: share.title, files: [], timers: [] };
  listings.set(token, open);
  const started: PikPakListing = { ...base, title: share.title, saveFolder: ["PikPak", share.title] };

  const inTarget = share.folders.filter((entry) => target !== null && entry.ids.includes(target));
  const folderOnly = !whole && (inTarget.length > 0 || target === "bare");
  const all = mode === "empty" ? [] : folderOnly ? inTarget : share.folders;
  // Folders known in all: every folder on the way to a file, and the root.
  const found = folderOnly ? Math.max(1, all.length) : new Set(all.flatMap((entry) => entry.ids)).size + 1;
  const perBatch = mode === "huge" ? 5 : 1;
  const stopAt = mode === "partial" && !partialFailed ? Math.ceil(all.length / 2) : all.length;
  if (stopAt < all.length) partialFailed = true;

  const batches: MockFolder[][] = [];
  for (let at = 0; at < stopAt; at += perBatch) batches.push(all.slice(at, Math.min(at + perBatch, stopAt)));
  if (batches.length === 0) batches.push([]);

  let read = 0;
  const state: PikPakListing = { ...started, folderOnly, focusFolderId: folderOnly ? target : null };
  batches.forEach((batch, index) => {
    open.timers.push(
      setTimeout(
        () => {
          const files = batch.flatMap((entry) => entry.files);
          open.files.push(...files);
          read += batch.length;
          const last = index === batches.length - 1;
          if (target !== null) {
            if (files.some((file) => file.id === target)) state.focusFileId = target;
            if (batch.some((entry) => entry.ids.includes(target))) state.focusFolderId = target;
          }
          state.foldersFound = found;
          state.foldersDone = last ? (stopAt < all.length ? Math.ceil(found / 2) : found) : Math.max(1, read);
          if (last) {
            state.status = stopAt < all.length ? "failed" : "done";
            state.problem = stopAt < all.length ? { kind: "network", message: "connection reset" } : null;
          }
          emit({ ...state, files: structuredClone(files) });
        },
        300 + index * (mode === "huge" ? 300 : 230),
      ),
    );
  });
  return started;
}

export function mockPikPakClose(token: string): void {
  for (const timer of listings.get(token)?.timers ?? []) clearTimeout(timer);
  listings.delete(token);
}

/** The chosen files of an open listing, in the listing's order. */
export function mockPikPakChosen(token: string, fileIds: string[]): { title: string; files: PikPakFile[] } {
  const open = listings.get(token);
  if (!open) throw new Error("the listing was dropped");
  const wanted = new Set(fileIds);
  const files = open.files.filter((file) => wanted.has(file.id));
  if (files.length === 0) throw new Error("no file was chosen");
  return { title: open.title, files };
}
