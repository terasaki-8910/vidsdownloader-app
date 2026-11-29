(() => {
  // The repeated step of a recorded list: every link the pattern matches, read from the page.
  const step = {
    pattern: "ul.list li a",
    label: "Seven",
    navigation: "link",
    hrefShape: `${location.host}/watch/{id}`,
  };
  const links = window.__vdlFlowReplay.links(step).map((link) => ({
    href: new URL(link.href).pathname,
    label: link.label,
  }));
  const out = document.createElement("pre");
  out.id = "vdl-result";
  out.textContent = JSON.stringify({ links });
  document.body.appendChild(out);
})();
