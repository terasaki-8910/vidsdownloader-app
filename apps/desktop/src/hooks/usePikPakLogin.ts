// "Log in to PikPak": the in-app browser's login for the PikPak site. Started from the share
// picker, the picker closes, and opens again on the same share with the same selection once
// the app has the login; a cancelled login drops that.
import { useEffect, useRef } from "react";
import type { View } from "../components/Sidebar";
import { useT } from "../i18n/I18nContext";
import { ipc } from "../ipc";
import { nextFrame } from "../lib/frame";
import { PIKPAK_DOMAIN, selectedAccount } from "../lib/sites";
import { usePikPak, type PikPakShare } from "../state/PikPakContext";
import { useSites } from "../state/SitesContext";

/** How long after the login page closed the account may still be on its way. */
const ACCOUNT_SETTLE_MS = 2_000;

interface PendingShare {
  share: PikPakShare;
  view: View;
  /** The login page was seen, so leaving it means the login ended. */
  started: boolean;
}

interface PikPakLoginOptions {
  view: View;
  showView: (view: View) => void;
  /** The site's account takes its login from somewhere else: the settings are where to fix it. */
  onNeedsSettings: () => void;
}

export function usePikPakLogin({ view, showView, onNeedsSettings }: PikPakLoginOptions) {
  const t = useT();
  const { sites, browser, startLogin, markNewAccount } = useSites();
  const adding = useRef(false);
  const { holdShare, releaseShare } = usePikPak();
  const pending = useRef<PendingShare | null>(null);

  const finish = useRef((_signedIn: boolean) => {});
  finish.current = (signedIn) => {
    const waiting = pending.current;
    if (!waiting) return;
    pending.current = null;
    if (signedIn) {
      showView(waiting.view);
      releaseShare(waiting.share);
    } else {
      releaseShare(null);
    }
  };

  useEffect(
    () =>
      ipc.on("pikpak-account", (account) => {
        if (account.signedIn) finish.current(true);
      }),
    [],
  );

  useEffect(() => {
    const waiting = pending.current;
    if (!waiting) return undefined;
    if (browser.mode === "login") {
      waiting.started = true;
      return undefined;
    }
    if (!waiting.started) return undefined;
    const timer = setTimeout(() => {
      void ipc.call("pikpak_account", {}).then(
        (account) => finish.current(account.signedIn),
        () => finish.current(false),
      );
    }, ACCOUNT_SETTLE_MS);
    return () => clearTimeout(timer);
  }, [browser.mode]);

  /**
   * `selected` is given by the picker, whose share is then held for after the login.
   * `accountId` names the account to log in; without it, the site's selected one.
   */
  async function login(selected?: string[], accountId?: number) {
    const share = selected ? holdShare(selected) : null;
    try {
      const site =
        sites.find((candidate) => candidate.domains.includes(PIKPAK_DOMAIN)) ??
        (await ipc.call("site_add", { url: `https://${PIKPAK_DOMAIN}/` }));
      let account = selectedAccount(site);
      if (accountId !== undefined) {
        // An account added a moment ago may not be in `sites` of this render yet.
        account =
          site.accounts.find((candidate) => candidate.id === accountId) ??
          (await ipc.call("sites_list", {}))
            .flatMap((candidate) => candidate.accounts)
            .find((candidate) => candidate.id === accountId) ??
          null;
      }
      if (!account || account.method.kind !== "inApp") {
        releaseShare(null);
        onNeedsSettings();
        return;
      }
      pending.current = share ? { share, view, started: false } : null;
      showView("browser");
      // Let the browser destination mount and report its bounds first.
      await nextFrame();
      if (!(await startLogin(site.id, account.id))) finish.current(false);
    } catch {
      pending.current = null;
      releaseShare(share);
    }
  }

  /** Adds one more account to the PikPak site and opens its login page. Rejects when it cannot be added. */
  async function addAccount() {
    const site = sites.find((candidate) => candidate.domains.includes(PIKPAK_DOMAIN));
    if (!site || adding.current) return;
    adding.current = true;
    try {
      const used = new Set(site.accounts.map((account) => account.label));
      let n = site.accounts.length + 1;
      while (used.has(t.sites.accountName(n))) n += 1;
      const added = await ipc.call("account_add", { siteId: site.id, label: t.sites.accountName(n) });
      markNewAccount(added.id);
      await login(undefined, added.id);
    } finally {
      adding.current = false;
    }
  }

  return { login, addAccount };
}
