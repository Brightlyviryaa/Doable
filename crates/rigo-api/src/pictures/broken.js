// What is wrong with a preview that can only be seen once it runs.
(() => {
  const overlay = document.querySelector("vite-error-overlay");
  if (overlay) {
    const said = overlay.shadowRoot?.querySelector(".message, .message-body")?.textContent;
    return { kind: "overlay", message: (said ?? "Vite error overlay is visible in the preview").trim().slice(0, 800) };
  }
  const root = document.getElementById("root");
  if (root && root.children.length === 0 && (document.body?.innerText ?? "").trim() === "") return { kind: "blank-root" };
  return null;
})()
