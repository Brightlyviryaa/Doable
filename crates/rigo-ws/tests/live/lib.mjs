// Shared by parity.mjs and leak.mjs. Uses the packages of the original service:
//   pnpm install --filter @doable/ws --filter @doable/shared
import { createRequire } from "node:module";
import { createHmac } from "node:crypto";
import { createServer } from "node:http";
import { spawn } from "node:child_process";
import { fileURLToPath } from "node:url";

export const ROOT = fileURLToPath(new URL("../../../../", import.meta.url));
const require = createRequire(ROOT + "services/ws/package.json");
export const { WebSocket } = require("ws");
export const Y = require("yjs");
export const SECRET = "live-test-jwt-secret";
export const INTERNAL = "live-test-internal-secret";
export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
export const project = (n) => `aaaaaaaa-0000-4000-8000-00000000000${n}`;
export const user = (n) => `cccccccc-0000-4000-8000-00000000000${n}`;

export function token(sub, extra = {}, key = SECRET) {
  const part = (o) => Buffer.from(JSON.stringify(o)).toString("base64url");
  const now = Math.floor(Date.now() / 1000);
  const body = `${part({ alg: "HS256" })}.${part({
    sub, email: `u${sub.slice(-1)}@example.com`, iss: "doable", iat: now, exp: now + 3600, ...extra,
  })}`;
  return `${body}.${createHmac("sha256", key).update(body).digest("base64url")}`;
}

/** Stands in for the API server; records what is saved. */
export function mockApi(port) {
  const saved = [];
  const server = createServer((req, res) => {
    let body = "";
    req.on("data", (c) => (body += c));
    req.on("end", () => {
      if (req.method === "POST") saved.push({ url: req.url, secret: req.headers["x-internal-secret"], body: JSON.parse(body) });
      res.setHeader("Content-Type", "application/json");
      res.end(JSON.stringify({ data: [{
        id: "m1", project_id: "p", user_id: "u", display_name: "Old", content: "hi",
        message_type: "user", mentions: null, parent_id: null, created_at: "2026-01-01T00:00:00.000Z",
      }] }));
    });
  });
  return new Promise((resolve) => server.listen(port, "127.0.0.1", () => resolve({ saved, close: () => server.close() })));
}

export async function start(command, args, port, apiPort, projects, extra = {}) {
  const child = spawn(command, args, {
    cwd: ROOT + "services/ws",
    stdio: ["ignore", "ignore", process.env.VERBOSE ? "inherit" : "ignore"],
    env: {
      PATH: process.env.PATH, HOME: process.env.HOME, DATABASE_URL: process.env.DATABASE_URL,
      JWT_SECRET: SECRET, INTERNAL_SECRET: INTERNAL, WS_PORT: String(port),
      API_URL: `http://127.0.0.1:${apiPort}`, DOABLE_PROJECTS_DIR: projects, RUST_LOG: "warn", ...extra,
    },
  });
  const base = `http://127.0.0.1:${port}`;
  for (let i = 0; i < 400; i++) {
    if (await fetch(`${base}/health`).then((r) => r.ok, () => false)) return { child, base };
    await sleep(100);
  }
  child.kill();
  throw new Error(`${command} did not start`);
}

export function connect(base, tok, options = {}) {
  const ws = new WebSocket(`${base.replace("http", "ws")}/${tok === null ? "" : `?token=${tok}`}`, options);
  const client = {
    ws, received: [], closed: null,
    send: (m) => ws.send(typeof m === "string" ? m : JSON.stringify(m)),
    /** Waits until `test` matches a message, and returns it. */
    async wait(test, ms = 5000) {
      const match = typeof test === "string" ? (m) => m.type === test : test;
      for (const end = Date.now() + ms; Date.now() < end; await sleep(5)) {
        const found = client.received.find(match);
        if (found) return found;
      }
      throw new Error(`timed out waiting for ${test}; got ${client.received.map((m) => m.type)}`);
    },
  };
  ws.on("message", (d) => client.received.push(JSON.parse(d)));
  ws.on("close", (code) => (client.closed = code));
  ws.on("error", () => (client.closed ??= "error"));
  ws.on("unexpected-response", (_, res) => { client.closed = `http ${res.statusCode}`; ws.terminate(); });
  return client;
}

export const internal = (base, path, body) =>
  fetch(base + path, {
    method: body ? "POST" : "GET",
    headers: { "X-Internal-Secret": INTERNAL, "Content-Type": "application/json" },
    body: body && JSON.stringify(body),
  });
