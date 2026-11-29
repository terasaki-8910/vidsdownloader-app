(() => {
  const path = (url) => (url ? new URL(url).pathname : null);
  function click(selector) {
    document.querySelector(selector).dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, button: 0 }));
    const drained = window.__vdlFlowRecorder.drain(false);
    const step = drained.steps[0];
    return {
      steps: drained.steps.length,
      navigation: step?.navigation ?? null,
      href: path(step?.href),
      navigating: path(drained.navigating),
    };
  }
  const out = document.createElement("pre");
  out.id = "vdl-result";
  out.textContent = JSON.stringify({
    // A new-window link opens in the browser's own view, so it is held like any other link,
    // also with the opener-like listener on window that takes such links.
    blank: click("#blank"),
    // A link the page takes over itself: a step that notes where the link points, not held.
    prevented: click("#prevented"),
    hash: click("#hash"),
  });
  document.body.appendChild(out);
})();
