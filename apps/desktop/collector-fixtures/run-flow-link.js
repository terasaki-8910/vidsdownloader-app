(() => {
  const anchor = document.querySelector("#watch");
  const click = () => anchor.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, button: 0 }));
  const proceeds = click();
  // The second press of a double click comes while the first one's navigation is held: no step,
  // and its own default is stopped too.
  const secondProceeds = click();
  const drained = window.__vdlFlowRecorder.drain(false);
  const step = drained.steps[0];
  const href = new URL(step.href);
  const out = document.createElement("pre");
  out.id = "vdl-result";
  out.textContent = JSON.stringify({
    steps: drained.steps.length,
    step: {
      navigation: step.navigation,
      href: href.pathname,
      hrefShape: step.hrefShape.slice(step.hrefShape.indexOf("/")),
      host: step.hrefShape.slice(0, step.hrefShape.indexOf("/")) === location.host,
    },
    navigating: new URL(drained.navigating).pathname,
    defaultPrevented: !proceeds,
    secondPrevented: !secondProceeds,
    path: location.pathname,
  });
  document.body.appendChild(out);
})();
