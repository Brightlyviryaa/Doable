// Whether a preview shows the app, and not an error or that it is still busy.
(() => {
  const overlay = document.querySelector("vite-error-overlay");
  const root = document.getElementById("root");
  const text = (document.body?.innerText ?? "").trim();
  if (overlay) {
    // The socket for changes cannot always be reached. The app works without it.
    const said = overlay.shadowRoot?.querySelector(".message")?.textContent ?? overlay.textContent ?? "";
    const socket = /failed to connect to websocket|\[vite\][^\n]*websocket|server connection lost|websocket connection[^\n]*fail/i;
    return socket.test(said) && ((root?.children.length ?? 0) > 0 || text !== "");
  }
  if (document.querySelector('[class*="err-"], pre[class="message"]')) return false;
  if ((document.body?.children.length ?? 0) === 0) return false;
  // Vite may still be at work on the first request. Documents have no app in the
  // root, but text beside it.
  if (root && root.children.length === 0 && text === "") return false;
  const busy = ["Internal Server Error", "504 (Outdated Optimize Dep)", "Starting dev server", "Starting preview", "Loading..."];
  if (busy.some((words) => text.includes(words))) return false;
  // Nothing was built yet.
  return !(text.includes("Dream it. Build it.") && (text.includes("pulse") || text.includes("Doable")));
})()
