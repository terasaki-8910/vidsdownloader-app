(() => {
  const drained = window.__vdlFlowRecorder.drain(false);
  const out = document.createElement("pre");
  out.id = "vdl-result";
  out.textContent = JSON.stringify({
    labels: drained.steps.map((step) => step.label),
    navigation: drained.steps.map((step) => step.navigation),
    carryGone: sessionStorage.getItem("__vdlFlowCarry") === null,
  });
  document.body.appendChild(out);
})();
