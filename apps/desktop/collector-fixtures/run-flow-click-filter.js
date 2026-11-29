(() => {
  const button = document.querySelector("#action");
  button.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, button: 0, ctrlKey: true }));
  button.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, button: 1 }));
  const out = document.createElement("pre");
  out.id = "vdl-result";
  out.textContent = JSON.stringify({ steps: window.__vdlFlowRecorder.drain(false).steps.length });
  document.body.appendChild(out);
})();
