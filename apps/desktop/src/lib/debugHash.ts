// Debug-only affordance so screenshots can reach any state without scripted
// clicks, e.g. #view=library, #view=settings, #theme=dark, #settings=adblock, #sheet=1, and for the
// mock backend #mockUrl=<url>, #mockLogin=<domain>, #mockMulti=1, #mockUpdate=available. The
// browser tray can be opened without clicks with #view=browser&mockCollect=1 (links) or
// #view=browser&mockCollect=images (page images). #view=browser&mockScroll=running|end|stopped|cap
// opens the links tray in that auto-scroll state (running stays running, cap holds 2,000 items).
// #view=browser&mockPick=empty|active|picked opens the element picker's states in the tray: "empty"
// is the played-videos group with nothing played (the empty-state line and its button), "active"
// the links tray while picking (banner, pressed head button, the mock page's pointer label), and
// "picked" the links tray with the result of pressing a link (the two choices).
// #view=browser&mockCollect=filter opens a YouTube search page with 48 links in the tray (the mock
// answers the look-up for each: 42 with an uploader, a length and a date, 6 that fail), and
// #view=browser&mockFilter=open|active|probing shows the tray's filter on it: "open" has the
// popover open with a filter (newest first, 1-10 min, NASA and JAXA, from 2026-11-01) applied,
// "active" the same filter with the popover closed (the chips under the head), and "probing" the
// look-up held at 12 of the 48 items, with no filter. With any of them the look-up has been asked
// for, as if the popover had been opened. Without #mockFilter the look-up starts when the popover
// is first opened, and the mock answers one item in about 100 ms, three at a time.
// #view=browser&mockSaved=1 seeds three saved pages: the "saved pages" list above the sites on the
// start page, and, with #mockUrl=<the URL of one of them> (through encodeURIComponent), the toolbar's
// filled star. List
// screenshots can use #select=<id>,<id> (in Downloads also #select=all: every row), then #menu=<id>
// and #confirm=delete; #listMenu=1 opens the Downloads list menu (the "..." at the right end of the
// head) once after load. For the mock backend, #mockQueue=big replaces the seeded queue with 1,510
// rows shaped like a long real list (ids 1-1510 in queue order: 1,429 done, 1 failed, 1 ready, 2
// failed, 27 done, 4 downloading, 46 queued), to try the list menu, the sort order and bulk removal.
// This is not app routing -- real navigation is plain React state. Collect-method screenshots use
// #view=methods, #mockCollectMethods=empty, #methodsMenu=<kind>-<id>, and
// #methodsDialog=<kind>-<id>. #pikpak=open|password|unavailable|network|partial|empty|huge opens
// the PikPak share picker, #pikpakAccount=in starts logged in to PikPak, #pikpakAccounts=<n> gives
// PikPak n accounts of which the first two are logged in, #pikpakLogin=auto logs in on an open
// PikPak login page by itself after a moment, and #pikpakRetry=1 adds downloads
// waiting to retry and for their turn and one waiting for the daily limit to reset
// (#settings=pikpak shows the settings). Read once on mount.
import type { Language, Theme } from "../ipc/contract";

export interface DebugHashState {
  view?: "downloads" | "library" | "sources" | "methods" | "browser" | "settings";
  theme?: Theme;
  language?: Language;
  /** Opens the settings view on this section (the same as #view=settings plus the section). */
  settingsSection?: "general" | "sites" | "pikpak" | "adblock" | "tools" | "updates";
  openSheet?: boolean;
  /** Selects a specific queue row (by id) for the detail panel/sheet, instead
   *  of the default "first row". Verification-only, e.g. to check the detail
   *  panel against a Done row's kv content. */
  detailJob?: number;
  /** Selects these ids in the currently shown list, focusing the last one. */
  select?: number[];
  /** Downloads only: #select=all selects every row. */
  selectAll?: boolean;
  /** Opens this row's menu under its ellipsis button after debug selection is applied. */
  menu?: number;
  /** Downloads only: opens the list menu at the right end of the head once after load. */
  listMenu?: boolean;
  /**
   * Mock backend only: "big" replaces the seeded queue with 1,510 rows shaped like a long real
   * list (see the list at the top of this file).
   */
  mockQueue?: "big";
  /** Runs the selection's Delete shortcut after debug selection is applied. */
  confirmDelete?: boolean;
  /** Forces the clipboard banner open without needing a real window-focus
   *  event. Verification-only. */
  forceClipboardBanner?: boolean;
  /** Mock backend only: start with this page open in the browser. */
  mockUrl?: string;
  /** Mock backend only: open the comments conflict dialog in Saved videos. */
  commentsConflict?: boolean;
  /** Mock backend only: open a page and start collecting links or page images. */
  mockCollect?: "links" | "images" | "played" | "filter";
  /**
   * Mock backend only: the tray's filter on the 48-link search page (see the list at the top of this
   * file); opens that page unless #mockCollect names another.
   */
  mockFilter?: "open" | "active" | "probing";
  /**
   * Mock backend only: open the links page and its tray in this auto-scroll state, which
   * stays as it is until a button changes it ("running" never ends by itself).
   */
  mockScroll?: "running" | "end" | "stopped" | "cap";
  /**
   * Mock backend only: open a page and its tray in one of the element picker's states (see
   * the list at the top of this file).
   */
  mockPick?: "empty" | "active" | "picked";
  /** Mock backend only: three saved pages (the start page's list; a filled star on their URLs). */
  mockSaved?: boolean;
  /**
   * Mock backend only: a two-step learned flow in the tray; "1" ends on a video (its first
   * replay mismatches), "pages" ends on series pages (a duplicate and a mismatch among six).
   */
  mockFlow?: boolean | "pages";
  /** Mock backend only: start in login mode for the site with this domain. */
  mockLogin?: string;
  /** Mock backend only: YouTube gets a second account. */
  mockMulti?: boolean;
  /** Mock backend only: X uses Firefox and Bilibili a cookies.txt file. */
  mockMethods?: boolean;
  /** Mock backend only: remove every saved collect rule and recorded flow. */
  mockCollectMethods?: "empty";
  /** Opens one collect-method row's menu once, e.g. "rule-2". */
  methodsMenu?: { kind: "rule" | "flow"; id: number };
  /** Opens one collect-method row's destination and quality dialog once. */
  methodsDialog?: { kind: "rule" | "flow"; id: number };
  /** Mock backend only: trash / forget leave side files ("sideFiles") or traces ("traces") behind. */
  mockErase?: "sideFiles" | "traces";
  /**
   * Mock backend only: Firefox has no profile ("none"), three ("many"), or the import
   * fails the way the Rust command does when a site could not be imported ("failing").
   */
  mockFirefox?: "none" | "many" | "failing";
  /**
   * Mock backend only: no sources at all ("empty"), or the three sources plus one with a very
   * long name and a very long collect-rule shape ("long").
   */
  mockSources?: "empty" | "long";
  /**
   * Mock backend only: what the update check finds (with no value: nothing, the queue as usual).
   * "latest" nothing new; "available" 0.2.0 ("availableLong" with notes that scroll); "busy"
   * 0.2.0 while two downloads run and stay running; "draining" the same, but they finish after
   * about 6 s; "skipped" 0.2.0, which the settings skip; "failing" 0.2.0, whose download fails
   * part way; "offline" the check fails. Every value but "busy" / "draining" starts with an idle
   * queue, and every value with all tools installed (no tools notice behind the dialog).
   */
  mockUpdate?: MockUpdate;
  /**
   * Opens the share picker at start on the mock's sample share: "open" as it is, "password"
   * asks for the share's password (1234), "unavailable" cannot be opened, "network" fails once,
   * "partial" stops with half the folders read, "empty" has no files, "huge" has 3,000.
   */
  pikpak?: MockPikPak;
  /** Mock backend only: the app already has a PikPak login. */
  pikpakAccountIn?: boolean;
  /** Mock backend only: PikPak has this many accounts, the first two logged in. */
  pikpakAccounts?: number;
  /** Mock backend only: "auto" logs in on an open PikPak login page after a moment. */
  pikpakLogin?: "auto";
  /** Mock backend only: PikPak downloads waiting to try again (job 17, with its record) and for a turn (18). */
  pikpakRetry?: boolean;
}

export type MockPikPak = "open" | "password" | "unavailable" | "network" | "partial" | "empty" | "huge";

export const MOCK_PIKPAKS: MockPikPak[] = ["open", "password", "unavailable", "network", "partial", "empty", "huge"];

export type MockUpdate =
  | "latest"
  | "available"
  | "availableLong"
  | "busy"
  | "draining"
  | "skipped"
  | "failing"
  | "offline";

const MOCK_UPDATES: MockUpdate[] = [
  "latest",
  "available",
  "availableLong",
  "busy",
  "draining",
  "skipped",
  "failing",
  "offline",
];

export function readDebugHash(): DebugHashState {
  if (!import.meta.env.DEV || typeof location === "undefined") return {};
  const params = new URLSearchParams(location.hash.replace(/^#/, ""));
  const state: DebugHashState = {};

  const view = params.get("view");
  if (
    view === "downloads" ||
    view === "library" ||
    view === "sources" ||
    view === "methods" ||
    view === "browser" ||
    view === "settings"
  ) {
    state.view = view;
  }

  const theme = params.get("theme");
  if (theme === "light" || theme === "dark" || theme === "system") state.theme = theme;

  const language = params.get("language");
  if (language === "ja" || language === "en") state.language = language;

  const settingsSection = params.get("settings");
  if (
    settingsSection === "general" ||
    settingsSection === "sites" ||
    settingsSection === "pikpak" ||
    settingsSection === "adblock" ||
    settingsSection === "tools" ||
    settingsSection === "updates"
  ) {
    state.settingsSection = settingsSection;
  }

  if (params.get("sheet") === "1") state.openSheet = true;

  const detailJob = params.get("detailJob");
  if (detailJob && /^\d+$/.test(detailJob)) state.detailJob = Number(detailJob);

  const select = params.get("select");
  if (select && /^\d+(,\d+)*$/.test(select)) state.select = select.split(",").map(Number);
  else if (select === "all") state.selectAll = true;
  const menu = params.get("menu");
  if (menu && /^\d+$/.test(menu)) state.menu = Number(menu);
  if (params.get("listMenu") === "1") state.listMenu = true;
  if (params.get("mockQueue") === "big") state.mockQueue = "big";
  if (params.get("confirm") === "delete") state.confirmDelete = true;

  if (params.get("forceClipboardBanner") === "1") state.forceClipboardBanner = true;

  const mockUrl = params.get("mockUrl");
  if (mockUrl) state.mockUrl = mockUrl;
  if (params.get("commentsConflict") === "1") state.commentsConflict = true;
  const mockCollect = params.get("mockCollect");
  if (mockCollect === "1") state.mockCollect = "links";
  else if (mockCollect === "images") state.mockCollect = "images";
  else if (mockCollect === "played") state.mockCollect = "played";
  else if (mockCollect === "filter") state.mockCollect = "filter";
  const mockFilter = params.get("mockFilter");
  if (mockFilter === "open" || mockFilter === "active" || mockFilter === "probing") state.mockFilter = mockFilter;
  const mockScroll = params.get("mockScroll");
  if (mockScroll === "running" || mockScroll === "end" || mockScroll === "stopped" || mockScroll === "cap") {
    state.mockScroll = mockScroll;
  }
  const mockPick = params.get("mockPick");
  if (mockPick === "empty" || mockPick === "active" || mockPick === "picked") state.mockPick = mockPick;
  if (params.get("mockSaved") === "1") state.mockSaved = true;
  if (params.get("mockFlow") === "1") state.mockFlow = true;
  else if (params.get("mockFlow") === "pages") state.mockFlow = "pages";
  const mockLogin = params.get("mockLogin");
  if (mockLogin) state.mockLogin = mockLogin;
  if (params.get("mockMulti") === "1") state.mockMulti = true;
  if (params.get("mockMethods") === "1") state.mockMethods = true;
  if (params.get("mockCollectMethods") === "empty") state.mockCollectMethods = "empty";
  const methodKey = /^(rule|flow)-(\d+)$/;
  const methodsMenu = params.get("methodsMenu")?.match(methodKey);
  if (methodsMenu) state.methodsMenu = { kind: methodsMenu[1] as "rule" | "flow", id: Number(methodsMenu[2]) };
  const methodsDialog = params.get("methodsDialog")?.match(methodKey);
  if (methodsDialog) {
    state.methodsDialog = { kind: methodsDialog[1] as "rule" | "flow", id: Number(methodsDialog[2]) };
  }
  const mockErase = params.get("mockErase");
  if (mockErase === "sideFiles" || mockErase === "traces") state.mockErase = mockErase;
  const mockFirefox = params.get("mockFirefox");
  if (mockFirefox === "none" || mockFirefox === "many" || mockFirefox === "failing") {
    state.mockFirefox = mockFirefox;
  }
  const mockSources = params.get("mockSources");
  if (mockSources === "empty" || mockSources === "long") state.mockSources = mockSources;
  const mockUpdate = params.get("mockUpdate");
  if (mockUpdate && (MOCK_UPDATES as string[]).includes(mockUpdate)) state.mockUpdate = mockUpdate as MockUpdate;

  const pikpak = params.get("pikpak");
  if (pikpak && (MOCK_PIKPAKS as string[]).includes(pikpak)) state.pikpak = pikpak as MockPikPak;
  if (params.get("pikpakAccount") === "in") state.pikpakAccountIn = true;
  if (params.get("pikpakLogin") === "auto") state.pikpakLogin = "auto";
  const pikpakAccounts = params.get("pikpakAccounts");
  if (pikpakAccounts && /^[1-9]\d?$/.test(pikpakAccounts)) state.pikpakAccounts = Number(pikpakAccounts);
  if (params.get("pikpakRetry") === "1") state.pikpakRetry = true;

  return state;
}
