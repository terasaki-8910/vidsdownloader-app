(() => {
  const replay = window.__vdlFlowReplay;
  const noNavigate = { navigate: false };
  const series = {
    pattern: "a.choice",
    label: "Watch",
    navigation: "link",
    hrefShape: `${location.host}/series/{num}`,
  };
  // The pressed element leads elsewhere, so a step that is not repeated takes the one /series/ link.
  const followed = replay.act(series, 0, "this", "document-1", noNavigate);
  // A repeated step never falls back to another link of the shape.
  const repeated = replay.act(series, 0, "allOfKind", "document-2", noNavigate);
  const missingShape = { ...series, hrefShape: `${location.host}/missing/{num}` };
  const mismatch = replay.act(missingShape, 0, "this", "document-3", noNavigate);
  // The page still carries the token the last step left: not ready until another document.
  const stale = replay.check(series, 0, "this", "document-1");
  // The recorded element is gone, but the page has the one link of the shape.
  const gone = { ...series, pattern: "a.removed" };
  const goneReady = replay.check(gone, 0, "this", null).ready;
  const goneRepeatedReady = replay.check(gone, 0, "allOfKind", null).ready;
  // Two different URLs of one shape are ambiguous for a step that is not repeated.
  const items = { pattern: "a.removed", label: "Item", navigation: "link", hrefShape: `${location.host}/item/{num}` };
  const ambiguousReady = replay.check(items, 0, "this", null).ready;
  // A recorded element inside the link (its title text) follows the link around it.
  const inner = { pattern: "div.items a.item span.title", label: "Item", navigation: "link", hrefShape: items.hrefShape };
  const innerFollowed = replay.act(inner, 1, "allOfKind", "document-4", noNavigate);
  const out = document.createElement("pre");
  out.id = "vdl-result";
  out.textContent = JSON.stringify({
    followed: new URL(followed.href).pathname,
    label: followed.label,
    repeatedMismatch: repeated.mismatch === true,
    mismatch: mismatch.mismatch === true && mismatch.clicked === false,
    staleReady: stale.ready,
    goneReady,
    goneRepeatedReady,
    ambiguousReady,
    innerFollowed: new URL(innerFollowed.href).pathname,
    innerLabel: innerFollowed.label,
    token: window.__vdlReplayDoc,
    path: location.pathname,
  });
  document.body.appendChild(out);
})();
