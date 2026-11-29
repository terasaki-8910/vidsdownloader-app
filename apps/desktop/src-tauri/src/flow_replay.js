// Page side of a flow replay, run in the hidden helper page. The app calls `check` until the step
// can be acted on, then `act` once. A step that left its page sets `window.__vdlReplayDoc` to a
// token before leaving, so the next step waits until a new document is there.
(() => {
  function elementAt(pattern, index) {
    const matches = [...document.querySelectorAll(pattern)];
    return { element: matches[index], count: matches.length };
  }

  function matchesShape(shape, value) {
    try {
      const url = new URL(value, location.href);
      if (url.protocol !== "http:" && url.protocol !== "https:") return false;
      const slash = shape.indexOf("/");
      if (slash < 0 || url.host.toLowerCase() !== shape.slice(0, slash).toLowerCase()) return false;
      const expected = shape.slice(slash).split("/");
      const actual = url.pathname.split("/");
      if (expected.length !== actual.length) return false;
      return expected.every((segment, index) => {
        if (segment === "{num}") return /^\d+$/.test(actual[index]);
        if (segment === "{id}") return actual[index].length > 0;
        return segment === actual[index];
      });
    } catch (_) {
      return false;
    }
  }

  function httpHref(anchor) {
    try {
      const url = new URL(anchor.href, location.href);
      return url.protocol === "http:" || url.protocol === "https:" ? url.href : null;
    } catch (_) {
      return null;
    }
  }

  function clean(text) {
    return (text || "").replace(/\s+/g, " ").trim();
  }

  // A card's name: its accessible name, else the first heading inside it (a list item whose text
  // also carries counts, comments and a description), else all of its text. Same rule as the
  // recorder's.
  function labelFor(element) {
    const heading = element.querySelector("h1, h2, h3, h4, h5, h6");
    const label =
      clean(element.getAttribute("aria-label")) ||
      clean(heading?.innerText || heading?.textContent) ||
      clean(element.innerText || element.textContent);
    return [...label].slice(0, 60).join("");
  }

  // Every distinct link of a link step's shape among the elements its pattern matches, in page
  // order, read from the live page so a list that grew since the recording is followed in full.
  // A thumbnail link without text and a title link to the same page count once, named by the one
  // that has a name.
  function links(step) {
    const seen = new Map();
    const out = [];
    for (const element of document.querySelectorAll(step.pattern)) {
      const link = ownLink(element, step.hrefShape);
      if (!link) continue;
      const known = seen.get(link.href);
      if (known) {
        if (!known.label) known.label = labelFor(link.anchor);
        continue;
      }
      const entry = { href: link.href, label: labelFor(link.anchor) };
      seen.set(link.href, entry);
      out.push(entry);
    }
    return out;
  }

  // The link a link step opens from its pressed element: the element's own anchor (or the anchor
  // around it) when its URL has the recorded shape.
  function ownLink(element, shape) {
    const anchor = element?.closest("a[href]");
    const href = anchor ? httpHref(anchor) : null;
    return href && matchesShape(shape, href) ? { anchor, href } : null;
  }

  // For a step that is not repeated: the one link on the page with the recorded shape, when the
  // pressed element itself no longer leads there (the page's markup changed). Several different
  // URLs of that shape are ambiguous and give none.
  function onlyLinkOfShape(shape) {
    let found = null;
    for (const anchor of document.querySelectorAll("a[href]")) {
      const href = httpHref(anchor);
      if (!href || !matchesShape(shape, href)) continue;
      if (found && found.href !== href) return null;
      found = found ?? { anchor, href };
    }
    return found;
  }

  function linkFor(step, element, scope) {
    return ownLink(element, step.hrefShape) ?? (scope === "this" ? onlyLinkOfShape(step.hrefShape) : null);
  }

  function check(step, index, scope, previousToken) {
    try {
      if (previousToken !== null && window.__vdlReplayDoc === previousToken) {
        return { ready: false, count: 0 };
      }
      const { element, count } = elementAt(step.pattern, index);
      if (element) return { ready: true, count };
      // A link step can go ahead without its element when the page has the one link of its shape.
      const ready = step.navigation === "link" && scope === "this" && onlyLinkOfShape(step.hrefShape) !== null;
      return { ready, count };
    } catch (_) {
      return { ready: false, count: 0 };
    }
  }

  function follow(link, token, options) {
    if (token !== null) window.__vdlReplayDoc = token;
    if (options.navigate !== false) setTimeout(() => location.assign(link.href), 30);
    return { ready: true, clicked: true, followed: true, href: link.href, label: labelFor(link.anchor) };
  }

  function act(step, index, scope, token, options = {}) {
    try {
      const { element } = elementAt(step.pattern, index);
      if (step.navigation === "link") {
        // Never a link of another shape: that would quietly collect the wrong page.
        const link = linkFor(step, element, scope);
        return link ? follow(link, token, options) : { ready: true, clicked: false, mismatch: true };
      }
      if (!element) return { ready: false, clicked: false };
      element.scrollIntoView({ block: "center", inline: "nearest", behavior: "auto" });
      const label = labelFor(element);
      if (step.navigation === "document" && token !== null) window.__vdlReplayDoc = token;
      element.click();
      return { ready: true, clicked: true, followed: false, label };
    } catch (_) {
      return { ready: true, clicked: false, mismatch: true };
    }
  }

  window.__vdlFlowReplay = { check, act, links, matchesShape };
})();
