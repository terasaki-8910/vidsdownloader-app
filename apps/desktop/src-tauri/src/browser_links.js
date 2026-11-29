// Runs in every page of the in-app browser's view (an initialization script). The app has one view
// and refuses windows a page opens, so a plain press on a link meant for a new window opens that
// link in this view instead (R19-4 A). Windows a page opens by itself stay refused. No IPC: it only
// navigates the page it runs in.
(() => {
  if (window.__vdlBrowserLinks) return;

  // The address a press would have opened in a new window, or null.
  function newWindowLink(event) {
    if (!event.isTrusted && !window.__vdlBrowserLinksAllowSynthetic) return null;
    if (event.button !== 0 || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return null;
    const element = event.target instanceof Element ? event.target : event.target?.parentElement;
    const anchor = element?.closest("a[href]");
    if (!anchor || anchor.hasAttribute("download")) return null;
    const target = (anchor.target || document.querySelector("base[target]")?.target || "").toLowerCase();
    if (["", "_self", "_top", "_parent"].includes(target)) return null;
    try {
      const url = new URL(anchor.href, location.href);
      return url.protocol === "http:" || url.protocol === "https:" ? url.href : null;
    } catch {
      return null;
    }
  }

  const api = {
    newWindowLink,
    open(url) {
      location.assign(url);
    },
    later(run) {
      setTimeout(run, 0);
    },
  };
  window.__vdlBrowserLinks = api;

  window.addEventListener("click", (event) => {
    const url = newWindowLink(event);
    if (!url) return;
    // Decided once every listener has had the press: only a press the page left to the browser
    // (whose new window the app refuses) opens here. A flow recording holds it itself.
    api.later(() => {
      if (!event.defaultPrevented) api.open(url);
    });
  });
})();
