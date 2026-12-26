// The PikPak share being picked from (its listing and files, fed by "pikpak-listing"
// events), the shares waiting their turn, and the app's PikPak login. Sits above
// JobsProvider, whose enqueue hands share links over to openShare.
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { ipc } from "../ipc";
import type { Events, PikPakAccount, PikPakFile, PikPakListing } from "../ipc/contract";
import { localTzOffsetSeconds } from "../lib/time";
import { errorMessage } from "../lib/url";

export interface PikPakSession {
  /** New for each share that is opened: the picker's own state starts over with it. */
  key: number;
  url: string;
  /** Selected from the start (the picker opened again after a login). */
  initialSelected: string[];
  /** null until pikpak_open resolves. */
  listing: PikPakListing | null;
  files: PikPakFile[];
  /** pikpak_open is on its way; `listing` may still be the previous try's. */
  opening: boolean;
  /** All of the share was asked for, although the URL points at one of its folders. */
  whole: boolean;
  /** The folder chosen for this share's files; null for the download folder. */
  destDir: string | null;
  /** pikpak_open itself was rejected. */
  error: string | null;
}

/** A share to open, or to open again. */
export interface PikPakShare {
  url: string;
  selected: string[];
  passCode: string | null;
  /** All of the share, although the URL points at one of its folders. */
  whole: boolean;
  destDir: string | null;
}

interface PikPakContextValue {
  session: PikPakSession | null;
  /** null until the first pikpak_account resolves. */
  account: PikPakAccount | null;
  /** Opens the picker on a share; while one is open, the next waits for it to close. */
  openShare: (url: string, destDir?: string | null) => void;
  /** Chooses the folder for the open share's files; null for the download folder. */
  chooseDestDir: (path: string | null) => void;
  /** Opens the current share again: with its password, or another try. */
  reopen: (passCode?: string) => void;
  /** Reads all of the share of which only the URL's folder was read. */
  openWhole: () => void;
  /** Closes the picker and moves on to the next waiting share. */
  closeShare: () => void;
  /** Closes the picker for a login; the waiting shares stay where they are. */
  holdShare: (selected: string[]) => PikPakShare | null;
  /** Opens a held share again; with null it is dropped and the next waiting one opens. */
  releaseShare: (share: PikPakShare | null) => void;
  /** Queues the chosen files of the open listing; resolves to the job ids. */
  enqueue: (fileIds: string[]) => Promise<number[]>;
  /** Forgets one account's PikPak login. */
  signOut: (accountId: number) => Promise<void>;
}

const PikPakContext = createContext<PikPakContextValue | null>(null);

export function PikPakProvider({ children }: { children: ReactNode }) {
  const [session, setSession] = useState<PikPakSession | null>(null);
  const [account, setAccount] = useState<PikPakAccount | null>(null);

  // The session as the callbacks see it, ahead of the render.
  const current = useRef<PikPakSession | null>(null);
  const token = useRef<string | null>(null);
  const passCode = useRef<string | null>(null);
  const whole = useRef(false);
  const waiting = useRef<PikPakShare[]>([]);
  const nextKey = useRef(1);
  // The newest pikpak_open; an older one that resolves later closes its own listing.
  const attempt = useRef(0);
  const inFlight = useRef(false);
  // Events that came before pikpak_open resolved with the token they belong to.
  const early = useRef<Events["pikpak-listing"][]>([]);

  const commit = useCallback((next: PikPakSession | null) => {
    current.current = next;
    setSession(next);
  }, []);

  useEffect(
    () =>
      // Subscribed from the start, so no event of a share that is opened later is missed.
      ipc.on("pikpak-listing", (event) => {
        if (event.token !== token.current) {
          if (inFlight.current) early.current.push(event);
          return;
        }
        const open = current.current;
        if (!open) return;
        const { files, ...listing } = event;
        commit({ ...open, listing, files: files.length > 0 ? open.files.concat(files) : open.files });
      }),
    [commit],
  );

  useEffect(() => {
    let eventSeen = false;
    const off = ipc.on("pikpak-account", (next) => {
      eventSeen = true;
      setAccount(next);
    });
    ipc.call("pikpak_account", {}).then(
      (next) => {
        if (!eventSeen) setAccount(next);
      },
      () => {},
    );
    return off;
  }, []);

  /** Forgets the listing on screen and tells the backend to stop it. */
  const drop = useCallback(() => {
    attempt.current += 1;
    inFlight.current = false;
    early.current = [];
    if (token.current !== null) void ipc.call("pikpak_close", { token: token.current }).catch(() => {});
    token.current = null;
  }, []);

  const load = useCallback(
    async (url: string) => {
      const run = attempt.current;
      inFlight.current = true;
      early.current = [];
      try {
        const result = await ipc.call("pikpak_open", {
          url,
          passCode: passCode.current,
          whole: whole.current,
        });
        if (run !== attempt.current) {
          void ipc.call("pikpak_close", { token: result.token }).catch(() => {});
          return;
        }
        inFlight.current = false;
        token.current = result.token;
        const mine = early.current.filter((event) => event.token === result.token);
        early.current = [];
        const open = current.current;
        if (!open) return;
        let listing: PikPakListing = result;
        const last = mine[mine.length - 1];
        // The events are newer than the answer unless the answer is already final.
        if (last && result.status === "listing") {
          const { files: _, ...state } = last;
          listing = state;
        }
        commit({ ...open, opening: false, listing, files: mine.flatMap((event) => event.files) });
      } catch (error) {
        if (run !== attempt.current) return;
        inFlight.current = false;
        const open = current.current;
        if (open) commit({ ...open, opening: false, listing: null, error: errorMessage(error) });
      }
    },
    [commit],
  );

  const start = useCallback(
    (share: PikPakShare) => {
      drop();
      passCode.current = share.passCode;
      whole.current = share.whole;
      commit({
        key: nextKey.current++,
        url: share.url,
        initialSelected: share.selected,
        listing: null,
        files: [],
        opening: true,
        whole: share.whole,
        destDir: share.destDir,
        error: null,
      });
      void load(share.url);
    },
    [commit, drop, load],
  );

  const advance = useCallback(() => {
    const next = waiting.current.shift();
    if (next) start(next);
  }, [start]);

  const openShare = useCallback(
    (url: string, destDir: string | null = null) => {
      const share = { url: url.trim(), selected: [], passCode: null, whole: false, destDir };
      if (!current.current) start(share);
      else if (current.current.url !== share.url && !waiting.current.some((other) => other.url === share.url)) {
        waiting.current.push(share);
      }
    },
    [start],
  );

  const chooseDestDir = useCallback(
    (destDir: string | null) => {
      if (current.current) commit({ ...current.current, destDir });
    },
    [commit],
  );

  const reopen = useCallback(
    (nextPassCode?: string) => {
      const open = current.current;
      if (!open) return;
      drop();
      if (nextPassCode !== undefined) passCode.current = nextPassCode;
      // The previous try's listing stays, so the password field does not blink away.
      commit({ ...open, files: [], opening: true, whole: whole.current, error: null });
      void load(open.url);
    },
    [commit, drop, load],
  );

  const openWhole = useCallback(() => {
    whole.current = true;
    reopen();
  }, [reopen]);

  const closeShare = useCallback(() => {
    if (!current.current) return;
    drop();
    commit(null);
    advance();
  }, [advance, commit, drop]);

  const holdShare = useCallback(
    (selected: string[]): PikPakShare | null => {
      const open = current.current;
      if (!open) return null;
      const held = { url: open.url, selected, passCode: passCode.current, whole: whole.current, destDir: open.destDir };
      drop();
      commit(null);
      return held;
    },
    [commit, drop],
  );

  const releaseShare = useCallback(
    (share: PikPakShare | null) => {
      if (share) {
        if (current.current) waiting.current.unshift(share);
        else start(share);
      } else if (!current.current) {
        advance();
      }
    },
    [advance, start],
  );

  const enqueue = useCallback(async (fileIds: string[]) => {
    if (token.current === null) throw new Error("the share's listing is gone");
    return ipc.call("pikpak_enqueue", {
      token: token.current,
      fileIds,
      tzOffsetSeconds: localTzOffsetSeconds(),
      destDir: current.current?.destDir,
    });
  }, []);

  const signOut = useCallback(async (accountId: number) => {
    await ipc.call("pikpak_sign_out", { accountId });
  }, []);

  const value = useMemo<PikPakContextValue>(
    () => ({ session, account, openShare, chooseDestDir, reopen, openWhole, closeShare, holdShare, releaseShare, enqueue, signOut }),
    [session, account, openShare, chooseDestDir, reopen, openWhole, closeShare, holdShare, releaseShare, enqueue, signOut],
  );

  return <PikPakContext.Provider value={value}>{children}</PikPakContext.Provider>;
}

export function usePikPak(): PikPakContextValue {
  const ctx = useContext(PikPakContext);
  if (!ctx) throw new Error("usePikPak() used outside <PikPakProvider>");
  return ctx;
}
