// The in-app browser's flow recorder (手順を覚える). The page never reaches the app: the app
// drains `window.__vdlFlowRecorder` every 200 ms. A step must outlive the page it was pressed on,
// so a plain link click that would load another document is held (its default prevented) until
// the next drain hands the step over and follows the link; any other press that unloads the page
// leaves its steps in sessionStorage for the next document of the same origin. The host puts
// `window.__vdlFlowGeneration = <n>;` before this script, which tags everything per recording.
//
// The link check listens on `document` in the bubble phase, before anything on `window`, where a
// script may take a click after the page is done with it: Tauri's opener plugin did that for
// new-window links (the app now leaves its link script out), and browser_links.js opens such links
// in this view from there. A new-window link is held like any other, since it opens in this view.
(() => {
  const generation = window.__vdlFlowGeneration;
  const previous = window.__vdlFlowRecorder;
  if (previous) {
    if (previous.generation === generation) return;
    previous.stop();
  }

  const steps = [];
  const recorded = new WeakMap();
  const clickableSelector = "a, button, [role='button'], [onclick]";
  const carryKey = "__vdlFlowCarry";
  let heldNavigation = null;
  let fallbackTimer = null;
  let lastDrain = Date.now();
  // One name per document, kept when a later recording installs the recorder again on it.
  window.__vdlFlowDocument ??= `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
  const documentId = window.__vdlFlowDocument;

  function stableClass(name) {
    if (!name || name.startsWith("vdl-")) return false;
    if (name.length >= 6 && /[a-z]/i.test(name) && /\d/.test(name)) return false;
    if (name.length >= 8 && /^[a-f\d]+$/i.test(name)) return false;
    return true;
  }

  function escapeName(name) {
    if (window.CSS?.escape) return CSS.escape(name);
    return name.replace(/[^a-zA-Z0-9_-]/g, (character) => `\\${character}`);
  }

  function segment(element) {
    const classes = [...element.classList].filter(stableClass).slice(0, 3);
    return `${element.tagName.toLowerCase()}${classes.map((name) => `.${escapeName(name)}`).join("")}`;
  }

  // cursor: pointer is inherited, so a pointer element counts only where the pointer starts
  // (its parent does not have it); a card's title text then resolves to the card.
  function startsPointer(element) {
    if (getComputedStyle(element).cursor !== "pointer") return false;
    const parent = element.parentElement;
    return !parent || getComputedStyle(parent).cursor !== "pointer";
  }

  function clickable(target) {
    for (let element = target instanceof Element ? target : target?.parentElement; element; element = element.parentElement) {
      if (element.matches(clickableSelector) || startsPointer(element)) return element;
    }
    return target instanceof Element ? target : null;
  }

  function patternFor(element) {
    const parts = [segment(element)];
    for (let ancestor = element.parentElement; ancestor && parts.length < 3; ancestor = ancestor.parentElement) {
      parts.unshift(segment(ancestor));
    }
    return parts.join(" ");
  }

  function matches(pattern) {
    try {
      return [...document.querySelectorAll(pattern)];
    } catch {
      return [];
    }
  }

  function rowFor(element, allMatches) {
    for (let ancestor = element.parentElement; ancestor; ancestor = ancestor.parentElement) {
      const rowMatches = allMatches.filter((candidate) => ancestor.contains(candidate));
      if (rowMatches.length >= 2) {
        return { rowIndex: rowMatches.indexOf(element), rowCount: rowMatches.length };
      }
    }
    return { rowIndex: 0, rowCount: 1 };
  }

  function clean(text) {
    return (text || "").replace(/\s+/g, " ").trim();
  }

  // A pressed card's name: its accessible name, else the first heading inside it (a list item
  // whose text also carries counts, comments and a description), else all of its text. The
  // replay names its results by the same rule (flow_replay.js).
  function labelFor(element) {
    const heading = element.querySelector("h1, h2, h3, h4, h5, h6");
    const label =
      clean(element.getAttribute("aria-label")) ||
      clean(heading?.innerText || heading?.textContent) ||
      clean(element.innerText || element.textContent) ||
      element.tagName.toLowerCase();
    return [...label].slice(0, 60).join("");
  }

  function describe(element) {
    const pattern = patternFor(element);
    const allMatches = matches(pattern);
    const pageIndex = allMatches.indexOf(element);
    const row = rowFor(element, allMatches);
    return {
      pattern,
      label: labelFor(element),
      url: location.href,
      matchCount: allMatches.length,
      rowIndex: row.rowIndex,
      rowCount: row.rowCount,
      pageIndex: pageIndex < 0 ? 0 : pageIndex,
    };
  }

  function segmentShape(value) {
    if (/^\d+$/.test(value)) return "{num}";
    // Keep this rule in step with collector.js: mixed letters and digits, or mixed case.
    if (value.length >= 8 && /^[A-Za-z0-9_-]+={0,2}$/.test(value)) {
      const mixesLettersAndDigits = /[A-Za-z]/.test(value) && /\d/.test(value);
      const mixesCase = value.length >= 10 && /[a-z]/.test(value) && /[A-Z]/.test(value);
      if (mixesLettersAndDigits || mixesCase) return "{id}";
    }
    return value;
  }

  function hrefShape(url) {
    return url.host.toLowerCase() + url.pathname.split("/").map(segmentShape).join("/");
  }

  function clearFallback() {
    if (fallbackTimer !== null) clearTimeout(fallbackTimer);
    fallbackTimer = null;
  }

  function removeCarry() {
    try {
      sessionStorage.removeItem(carryKey);
    } catch {}
  }

  function carry() {
    if (steps.length === 0) return;
    try {
      sessionStorage.setItem(carryKey, JSON.stringify({ generation, at: Date.now(), steps }));
    } catch {}
  }

  // Steps the previous document of this tab could not hand over before it unloaded (same origin
  // only). The last of them is the press that loaded this document, unless the recorder held it
  // as a link; earlier ones did not leave their page.
  function restoreCarry() {
    let saved = null;
    try {
      const text = sessionStorage.getItem(carryKey);
      sessionStorage.removeItem(carryKey);
      if (text) saved = JSON.parse(text);
    } catch {}
    if (!saved || saved.generation !== generation || !Array.isArray(saved.steps)) return;
    if (typeof saved.at !== "number" || Date.now() - saved.at >= 30000) return;
    const carried = saved.steps.filter((step) => step && typeof step === "object");
    carried.forEach((step, index) => {
      const last = index === carried.length - 1;
      if (!last || step.navigation === "link") {
        steps.push(step);
        return;
      }
      // A link the page took over itself (a client-side router) that landed where it points is
      // a link: a replay can open its address instead of pressing it.
      steps.push({ ...step, navigation: landedAt(step.href) ? "link" : "document" });
    });
  }

  function landedAt(href) {
    if (!href) return false;
    try {
      const target = new URL(href);
      return target.origin === location.origin && target.pathname === location.pathname;
    } catch {
      return false;
    }
  }

  function record(event) {
    if (!event.isTrusted && !window.__vdlFlowAllowSynthetic) return;
    if (event.button !== 0 || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return;
    // A press while a link's navigation waits to be handed over belongs to a page that is about to
    // go: it is not a step, and a link it hits must not navigate past the held one.
    if (heldNavigation !== null) {
      event.preventDefault();
      return;
    }
    const element = clickable(event.target);
    if (!element) return;
    // `doc` names the document the press happened on: the app compares it with the next step's
    // (or the page's when recording ends) to tell which presses loaded another document.
    const step = { ...describe(element), navigation: "none", doc: documentId };
    steps.push(step);
    recorded.set(event, step);
  }

  function sameDocumentHashChange(url) {
    if (!url.hash) return false;
    const current = new URL(location.href);
    current.hash = "";
    const candidate = new URL(url.href);
    candidate.hash = "";
    return current.href === candidate.href;
  }

  function holdLinkNavigation(event) {
    const step = recorded.get(event);
    if (!step) return;
    const target = event.target;
    const element = target instanceof Element ? target : target?.parentElement;
    const anchor = element?.closest("a[href]");
    if (!anchor) return;

    if (anchor.hasAttribute("download")) return;

    let url;
    try {
      url = new URL(anchor.href, location.href);
    } catch {
      return;
    }
    if (!["http:", "https:"].includes(url.protocol) || sameDocumentHashChange(url)) return;
    // The page takes this link over itself: note where it points. Whether the press then left
    // the page is told by the next document (restoreCarry, or the app comparing documents).
    if (event.defaultPrevented) {
      step.href = url.href;
      step.hrefShape = hrefShape(url);
      return;
    }
    if (Date.now() - lastDrain > 3000) return;

    event.preventDefault();
    step.navigation = "link";
    step.href = url.href;
    step.hrefShape = hrefShape(url);
    heldNavigation = url.href;
    clearFallback();
    fallbackTimer = setTimeout(() => {
      fallbackTimer = null;
      const destination = heldNavigation;
      heldNavigation = null;
      if (!destination) return;
      carry();
      location.assign(destination);
    }, 2000);
  }

  // The steps move to sessionStorage, so a page restored from the back-forward cache does not
  // hand them over a second time.
  function pagehide() {
    carry();
    steps.splice(0, steps.length);
  }

  function stop() {
    document.removeEventListener("click", record, true);
    document.removeEventListener("click", holdLinkNavigation, false);
    window.removeEventListener("pagehide", pagehide);
    clearFallback();
    const destination = heldNavigation;
    heldNavigation = null;
    removeCarry();
    delete window.__vdlFlowRecorder;
    if (destination) location.assign(destination);
  }

  restoreCarry();
  document.addEventListener("click", record, true);
  document.addEventListener("click", holdLinkNavigation, false);
  window.addEventListener("pagehide", pagehide);
  window.__vdlFlowRecorder = {
    generation,
    drain(follow = true) {
      lastDrain = Date.now();
      clearFallback();
      const destination = heldNavigation;
      heldNavigation = null;
      if (destination && follow) setTimeout(() => location.assign(destination), 30);
      return {
        steps: steps.splice(0, steps.length),
        navigating: destination,
        doc: documentId,
        url: location.href,
      };
    },
    describe,
    matches,
    stop,
  };
})();
