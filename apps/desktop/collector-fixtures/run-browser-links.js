(() => {
  const links = window.__vdlBrowserLinks;
  const queued = [];
  const opened = [];
  // The decision waits until every listener has had the press; here it runs when asked.
  links.later = (run) => queued.push(run);
  links.open = (url) => opened.push(new URL(url).pathname);
  window.__vdlBrowserLinksAllowSynthetic = true;
  function press(selector, init = {}) {
    document
      .querySelector(selector)
      .dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, button: 0, ...init }));
    while (queued.length) queued.shift()();
  }
  press("#blank");
  press("#named");
  press("#same");
  press("#handled");
  press("#script");
  press("#download");
  press("#blank", { ctrlKey: true });
  press("#blank", { button: 1 });
  const out = document.createElement("pre");
  out.id = "vdl-result";
  out.textContent = JSON.stringify({ opened, path: location.pathname });
  document.body.appendChild(out);
})();
