(() => {
  document.querySelector("#action").dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, button: 0 }));
  window.dispatchEvent(new Event("pagehide"));
  const saved = JSON.parse(sessionStorage.getItem("__vdlFlowCarry"));
  // The steps moved to sessionStorage: the page itself has none left to hand over twice.
  const left = window.__vdlFlowRecorder.drain(false).steps.length;
  const out = document.createElement("pre");
  out.id = "vdl-result";
  out.textContent = JSON.stringify({
    generation: saved.generation,
    steps: saved.steps.length,
    label: saved.steps[0].label,
    recent: Date.now() - saved.at < 30000,
    left,
  });
  document.body.appendChild(out);
})();
