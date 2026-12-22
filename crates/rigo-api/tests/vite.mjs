// Stands in for Vite in the tests: a page, some code, and a WebSocket.
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";

const option = (name) => process.argv[process.argv.indexOf(name) + 1];
const base = option("--base");
if (existsSync("broken")) {
  console.error("Error: it is broken, key " + process.env.SECRET_KEY);
  process.exit(3);
}
if (process.argv[2] === "build") {
  await new Promise((done) => setTimeout(done, 300));
  console.log("built, key " + process.env.SECRET_KEY);
  mkdirSync(option("--outDir") + "/assets", { recursive: true });
  writeFileSync("dist/index.html", `<html><head></head><p>${process.argv.includes("--base") ? base : "/"}`);
  writeFileSync("dist/assets/a.js", JSON.stringify({ mode: process.env.NODE_ENV, key: process.env.VITE_DOABLE_PROJECT_KEY, database: process.env.DATABASE_URL }));
  process.exit(0);
}
let slow = 2;
const page = `<!doctype html><html><head><title>Shop</title></head><body><p>hello</p>
<script src="${base}once.js"></script><script src="${base}a.js"></script><img src="${base}none.png"></body></html>`;

const server = createServer((request, response) => {
  const say = (status, type, text) => response.writeHead(status, { "content-type": type, etag: "x" }).end(text);
  const path = request.url.split("?")[0];
  if (path === base) return say(200, "text/html", page);
  if (path === "/") return response.writeHead(302, { location: base }).end();
  if (path === `${base}a.js`) return say(200, "text/html", "x".repeat(300 * 1024));
  if (path === `${base}once.js`) {
    // An error that is gone the next time.
    const wrong = existsSync("oops");
    rmSync("oops", { force: true });
    return say(200, "text/javascript", wrong ? `const o = document.createElement("vite-error-overlay");
      o.attachShadow({ mode: "open" }).innerHTML = '<p class="message">Oops</p>'; document.body.append(o);` : "");
  }
  if (path === `${base}slow.ts`) return slow-- > 0 ? say(504, "text/plain", "wait") : say(200, "text/plain", "done");
  if (path === `${base}env`) return say(200, "text/plain", JSON.stringify({ url: request.url, env: process.env, headers: request.headers }));
  if (path === "/src/x.ts") return say(200, "text/javascript", "by page");
  if (path.includes("/deps/")) return request.socket.destroy();
  if (path.startsWith(`${base}src/`)) return say(200, "text/javascript", "export {}");
  say(404, "text/plain", "none");
});
server.on("upgrade", (request, socket) => {
  const key = createHash("sha1").update(request.headers["sec-websocket-key"] + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
  socket.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${key.digest("base64")}\r\n\r\n`);
  const text = Buffer.from(request.url);
  socket.write(Buffer.concat([Buffer.from([0x81, text.length]), text]));
  socket.on("error", () => {});
});
server.listen(Number(option("--port")), option("--host"), () => {
  console.log(`warning: a@b.example ${process.cwd()}/src/x.ts\n  Local: http://x${base}`);
});
process.on("SIGTERM", () => process.exit(0));
