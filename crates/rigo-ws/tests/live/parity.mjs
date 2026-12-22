// Runs one scenario and fails if clients could tell the server from the
// TypeScript one it replaced (other than the differences noted below).
// expected.json holds what that server answered, recorded just before it was
// removed.
//   DATABASE_URL=... node crates/rigo-ws/tests/live/parity.mjs
import { mkdtempSync, mkdirSync, readFileSync, writeFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { isDeepStrictEqual } from "node:util";
import { INTERNAL, ROOT, Y, connect, internal, mockApi, project, sleep, start, token, user } from "./lib.mjs";

const P = project(1);

// Times and generated ids differ between runs. Document updates are compared by
// the text they produce, not by their bytes.
function normal(value, key) {
  if (Array.isArray(value)) return value.map((v) => normal(v));
  if (value && typeof value === "object")
    return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, normal(v, k)]));
  if (["joinedAt", "lastActiveAt", "createdAt"].includes(key))
    return /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z$/.test(value) ? "<time>" : `bad time ${value}`;
  if (key === "id" && /^[0-9a-f-]{36}$/.test(value)) return "<uuid>";
  return value;
}

async function scenario(base, dir, api) {
  const out = {};
  mkdirSync(join(dir, P), { recursive: true });
  writeFileSync(join(dir, P, "app.ts"), "const a = '😀';\nconst b = 1;\n");

  // HTTP
  const http = async (path, init) => {
    const r = await fetch(base + path, init);
    const text = await r.text();
    return [r.status, r.headers.get("access-control-allow-origin"), text.startsWith("{") ? JSON.parse(text) : text];
  };
  out.http = {
    health: await http("/health"),
    missing: await http("/nope"),
    options: await http("/internal/broadcast", { method: "OPTIONS" }),
    noSecret: await http("/internal/broadcast", { method: "POST", body: "{}" }),
    noSecretPresence: await http(`/internal/presence/${P}`),
    wrongMethod: (await internal(base, "/internal/broadcast")).status,
    badJson: await http("/internal/broadcast", { method: "POST", body: "{", headers: { "X-Internal-Secret": INTERNAL } }),
    inactive: await (await internal(base, `/internal/collab-active/${P}`)).json(),
    unhandled: await (await internal(base, "/internal/yjs/write", { projectId: P, filePath: "x", content: "x", operation: "write" })).json(),
  };

  // Rejected connections
  const outcome = async (tok, options) => {
    const c = connect(base, tok, options);
    for (let i = 0; i < 400 && c.closed === null; i++) await sleep(5);
    return c.closed;
  };
  out.rejected = {
    none: await outcome(null),
    garbage: await outcome("x"),
    wrongKey: await outcome(token(user(1), {}, "other")),
    expired: await outcome(token(user(1), { exp: 1 })),
    wrongIssuer: await outcome(token(user(1), { iss: "x" })),
    origin: await outcome(token(user(1)), { origin: "https://evil.example" }),
  };

  // Rooms
  const a = connect(base, token(user(1)));
  const b = connect(base, token(user(2)));
  const stranger = connect(base, token(user(3)));
  await Promise.all([a, b, stranger].map((c) => c.wait("connected")));
  a.send("{not json");
  await a.wait("error");
  stranger.send({ type: "room:join", projectId: P });
  await stranger.wait("error");
  stranger.received.length = 0;
  for (const id of [project(3), "not-a-uuid"]) {
    stranger.send({ type: "room:join", projectId: id });
    await stranger.wait("error");
    out[`join ${id}`] = normal(stranger.received.splice(0));
  }
  stranger.send({ type: "room.join", roomId: project(2) });
  await stranger.wait("chat:history");
  a.send({ type: "room:join", projectId: P });
  await a.wait("chat:history");
  b.send({ type: "room:join", projectId: P });
  await b.wait("chat:history");
  const a2 = connect(base, token(user(1)));
  await a2.wait("connected");
  a2.send({ type: "room:join", projectId: P });
  await a2.wait("chat:history");
  a2.received.length = 0;

  // One message at a time, so ordering between senders is fixed.
  const say = async (from, message) => { from.send(message); await sleep(60); };
  await say(a2, { type: "heartbeat" });
  await say(a2, { type: "presence:update", data: { currentFile: "app.ts", currentView: "preview" } });
  await say(a2, { type: "presence:update", data: { currentFile: null } });
  await say(b, { type: "awareness:file_open", filePath: "app.ts" });
  await say(b, { type: "awareness:file_open", filePath: "b.ts" });
  await say(b, { type: "awareness:file_close", filePath: "app.ts" });
  await say(b, { type: "awareness:selection", data: { filePath: "b.ts", startLine: 1, endLine: 2, startCol: 0, endCol: 4 } });
  await say(b, { type: "cursor:move", filePath: "b.ts", line: 3, column: 7 });
  await say(b, { type: "chat:typing", typing: true });
  await say(b, { type: "chat:send", data: { content: "halo 😀", mentions: ["x"], parentId: "p1" } });
  await say(b, { type: "chat:send", data: { content: "again" } });
  await say(b, { type: "ai:typing", isTyping: true });
  await say(b, { type: "visual-edit:select", selector: "#x", boundingRect: { x: 1.5, y: 2, width: 3, height: 4 } });
  await say(a, { type: "visual-edit:select", selector: "#x", boundingRect: { x: 1, y: 2, width: 3, height: 4 } });
  await say(b, { type: "visual-edit:deselect" });
  await say(a, { type: "visual-edit:select", selector: "#x", boundingRect: { x: 1, y: 2, width: 3, height: 4 } });
  await say(a, { type: "visual-edit:style-change", selector: "#x", property: "color", value: "red" });
  await say(a, { type: "visual-edit:text-change", selector: "#x", newText: "t" });
  await say(a, { type: "visual-edit:cursor-move", x: 10.25, y: 20 });
  a.send({ type: "visual-edit:cursor-move", x: 1, y: 1 });
  await say(a, { type: "visual-edit:cursor-move", x: 2, y: 2 });
  await say(a, { type: "visual-edit:preview-refresh" });
  await say(a, { type: "design-comment:add", data: { id: "c1", xPercent: 1.5, yPercent: 2, selector: null, pagePath: "/", content: "c", parentId: null } });
  await say(a, { type: "design-comment:resolve", commentId: "c1" });
  await say(a, { type: "design-comment:unresolve", commentId: "c1" });
  await say(a, { type: "design-comment:delete", commentId: "c1" });
  await say(a, { type: "from-the-future" });
  await internal(base, "/internal/broadcast", { projectId: P, message: { type: "ai:status", messageId: "1", data: { n: 1 } }, excludeUserId: user(2) });
  await sleep(60);
  out.presence = normal(await (await internal(base, `/internal/presence/${P}`)).json());
  out.active = await (await internal(base, `/internal/collab-active/${P}`)).json();
  out.a = normal(a.received.splice(0));
  out.a2 = normal(a2.received.splice(0));
  out.b = normal(b.received.splice(0));
  out.stranger = normal(stranger.received.splice(0));

  // Documents, with real Yjs clients
  const attach = (client) => {
    const doc = new Y.Doc();
    client.ws.on("message", (d) => {
      const m = JSON.parse(d);
      if (m.type === "yjs:update" || m.type === "yjs:sync-response") Y.applyUpdate(doc, Buffer.from(m.data, "base64"), "remote");
    });
    doc.on("update", (u, origin) => origin === "remote" || client.send({ type: "yjs:update", data: Buffer.from(u).toString("base64") }));
    return { doc, text: (f) => doc.getMap("files").get(f)?.toString() };
  };
  const da = attach(a), db = attach(b);
  a.send({ type: "yjs:sync-request" });
  b.send({ type: "yjs:sync-request" });
  await sleep(100);
  a.send({ type: "yjs:sync-request", filePath: "app.ts" });
  out.sync = { ...(await a.wait((m) => m.filePath === "app.ts")), data: "" };
  da.doc.getMap("files").get("app.ts").insert(11, "é😀");
  await sleep(100);
  b.send({ type: "yjs:sync-request", filePath: "app.ts" });
  await sleep(100);
  db.doc.getMap("files").get("app.ts").delete(0, 5);
  await sleep(100);
  const write = async (body) => {
    const r = await internal(base, "/internal/yjs/write", { projectId: P, ...body });
    return [r.status, await r.text()].map((x) => { try { return JSON.parse(x); } catch { return x; } });
  };
  out.edits = [
    await write({ filePath: "app.ts", operation: "edit", oldString: "b = 1", newString: "b = 22" }),
    await write({ filePath: "app.ts", operation: "edit", oldString: "absent", newString: "x" }),
    await write({ filePath: "app.ts", operation: "edit", oldString: "\n", newString: ";" }),
    // Not "\n" to "\r\n": the original replaces inside its own replacement.
    await write({ filePath: "app.ts", operation: "edit", oldString: "\n", newString: " //\t", replaceAll: true }),
    await write({ filePath: "new/dir/n.ts", operation: "write", content: "baru 😀\n" }),
    await write({ filePath: "new/dir/n.ts", operation: "write", content: "" }),
    await write({ filePath: "new/dir/n.ts", operation: "write", content: "baru lagi 😀\n" }),
    await write({ filePath: "app.ts", operation: "edit", newString: "x" }),
    await write({ filePath: "../../escape", operation: "write", content: "x" }),
  ];
  await sleep(1300);
  const files = ["app.ts", "new/dir/n.ts"];
  out.text = files.map((f) => [f, da.text(f), db.text(f), readFileSync(join(dir, P, f), "utf8")]);
  out.converged = out.text.every(([, x, y, z]) => x === y && y === z);

  // Leaving
  a.received.length = b.received.length = 0;
  a2.ws.close();
  await sleep(100);
  out.afterOneTab = normal(b.received.splice(0));
  await say(a, { type: "room:leave" });
  out.afterLeave = normal(b.received.splice(0));
  for (const c of [a, b, stranger]) c.ws.close();
  await sleep(100);
  out.saved = normal(api.saved.splice(0));
  return out;
}

const dir = mkdtempSync(join(tmpdir(), "rigo-parity-"));
const run = async (name, command, args, port) => {
  const api = await mockApi(port + 100);
  const { child, base } = await start(command, args, port, port + 100, join(dir, name));
  try {
    return await scenario(base, join(dir, name), api);
  } finally {
    child.kill();
    api.close();
  }
};
try {
  const ts = JSON.parse(readFileSync(new URL("expected.json", import.meta.url), "utf8"));
  // Through JSON, as the recording went: it drops undefined fields.
  const rust = JSON.parse(JSON.stringify(await run("rust", process.env.RIGO_WS ?? ROOT + "target/release/rigo-ws", [], 4152)));
  let failed = 0;
  for (const key of Object.keys(ts)) {
    if (isDeepStrictEqual(ts[key], rust[key])) { console.log(`same  ${key}`); continue; }
    failed++;
    console.log(`DIFF  ${key}`);
    const lines = (v) => (Array.isArray(v) ? v : Object.entries(v)).map((x) => JSON.stringify(x));
    const [x, y] = [lines(ts[key]), lines(rust[key])];
    for (let i = 0; i < Math.max(x.length, y.length); i++)
      if (x[i] !== y[i]) console.log(`  ts:   ${x[i]?.slice(0, 400)}\n  rust: ${y[i]?.slice(0, 400)}`);
  }
  if (!rust.converged) { failed++; console.log("rust clients and disk did not converge"); }
  console.log(failed ? `${failed} difference(s)` : "no differences");
  process.exitCode = failed ? 1 : 0;
} finally {
  rmSync(dir, { recursive: true, force: true });
}
