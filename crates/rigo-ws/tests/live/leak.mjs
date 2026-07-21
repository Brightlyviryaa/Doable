// Proves that memory returns to where it started. Takes about 100 seconds.
//   DATABASE_URL=... node crates/rigo-ws/tests/live/leak.mjs
import { execFileSync } from "node:child_process";
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { ROOT, Y, connect, internal, mockApi, project, sleep, start, token, user } from "./lib.mjs";

const BINARY = process.env.RIGO_WS ?? ROOT + "target/release/rigo-ws";
const ROUNDS = Number(process.env.ROUNDS ?? 8), PROJECTS = 200;
const dir = mkdtempSync(join(tmpdir(), "rigo-leak-"));
const failures = [];
const check = (ok, what) => { console.log(`${ok ? "ok  " : "FAIL"} ${what}`); ok || failures.push(what); };
const mb = (bytes) => (bytes / 1048576).toFixed(1) + " MB";
const run = (command, ...args) => { try { return execFileSync(command, args, { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] }); } catch (e) { return e.stdout ?? ""; } };
const rss = (pid) => Number(run("ps", "-o", "rss=", "-p", String(pid))) * 1024;
// macOS compresses and pages out idle memory, which lowers RSS at random. The
// physical footprint counts that memory too.
const footprint = (pid) => {
  const m = run("vmmap", "-summary", String(pid)).match(/Physical footprint:\s+([\d.]+)([KMG])/);
  return m ? Number(m[1]) * { K: 1024, M: 1048576, G: 1073741824 }[m[2]] : null;
};
// Live allocations, which unlike RSS do not depend on what the allocator keeps.
const heap = (pid) => {
  const m = run("heap", "-s", String(pid)).match(/All zones: (\d+) nodes \((\d+) bytes\)/);
  return m ? { nodes: Number(m[1]), bytes: Number(m[2]) } : null;
};
const stats = async (base) => (await internal(base, "/internal/stats")).json();
const idle = (s) => Object.values(s).every((v) => v === 0);

/** Two people join a project, work on a file, and go away in different ways. */
async function session(base, n, round) {
  const id = `dddddddd-0000-4000-8000-${n.toString(16).padStart(12, "0")}`;
  const who = [user(1), user(2)].map((u) => connect(base, token(u)));
  try {
    for (const c of who) { await c.wait("connected"); c.send({ type: "room:join", projectId: id }); await c.wait("room:joined"); }
    const [a, b] = who;
    a.send({ type: "yjs:sync-request", filePath: "src/app.ts" });
    const sync = await a.wait("yjs:sync-response");
    const doc = new Y.Doc();
    Y.applyUpdate(doc, Buffer.from(sync.data, "base64"), "remote");
    doc.on("update", (u, origin) => origin === "remote" || a.send({ type: "yjs:update", data: Buffer.from(u).toString("base64") }));
    const text = doc.getMap("files").get("src/app.ts");
    for (let i = 0; i < 30; i++) { text.insert(0, "const x = 1;\n"); text.delete(0, 13); }
    for (let i = 0; i < 5; i++) b.send({ type: "awareness:file_open", filePath: `f${round}-${i}` });
    b.send({ type: "cursor:move", filePath: "x", line: i32(n), column: 1 });
    b.send({ type: "chat:send", data: { content: "halo".repeat(50) } });
    await internal(base, "/internal/yjs/write", { projectId: id, filePath: "src/new.ts", operation: "write", content: "y".repeat(20_000) + round });
    b.send({ type: "heartbeat" });
    await b.wait("heartbeat_ack");
  } finally {
    // Clean close, broken connection, or leaving first.
    if (n % 3 === 0) who[0].send({ type: "room:leave" });
    for (const c of who) n % 3 === 1 ? c.ws.terminate() : c.ws.close();
  }
}
const i32 = (n) => n % 1000;

async function churn(server) {
  const { child, base } = server;
  const samples = [];
  for (let round = 0; round < ROUNDS; round++) {
    const queue = Array.from({ length: PROJECTS }, (_, i) => i + 1);
    await Promise.all(Array.from({ length: 25 }, async () => { for (let n; (n = queue.pop()); ) await session(base, n, round); }));
    let s;
    for (let i = 0; i < 100 && !idle((s = await stats(base))); i++) await sleep(100);
    const h = heap(child.pid);
    samples.push({ rss: rss(child.pid), footprint: footprint(child.pid), heap: h });
    console.log(`     round ${round + 1}: ${PROJECTS * 2} sessions, RSS ${mb(samples.at(-1).rss)}, footprint ${mb(samples.at(-1).footprint ?? 0)}${h ? `, live heap ${mb(h.bytes)} in ${h.nodes} allocations` : ""}, left over ${JSON.stringify(s)}`);
    if (!idle(s)) return check(false, "everything is released after each round");
  }
  check(true, "everything is released after each round");
  const [from, to] = [samples[2], samples.at(-1)];
  if (from.heap) check(to.heap.bytes < from.heap.bytes + 262144, `live heap is flat: ${mb(from.heap.bytes)} after round 3, ${mb(to.heap.bytes)} after round ${ROUNDS}`);
  // Single readings jump around with memory pressure; growth shows in the peaks.
  for (const [key, name] of [["rss", "RSS"], ["footprint", "physical footprint"]]) {
    if (!samples[0][key]) continue;
    const peak = (part) => Math.max(...part.map((x) => x[key]));
    const [early, late] = [peak(samples.slice(0, ROUNDS / 2)), peak(samples.slice(ROUNDS / 2))];
    check(late < early * 1.15 + 4 * 1048576, `${name} is flat: peak ${mb(early)} in the first half, ${mb(late)} in the second`);
  }
  const leaks = run("leaks", String(child.pid)).match(/(\d+) leaks for (\d+) total leaked bytes/);
  if (leaks) check(leaks[1] === "0", `macOS leaks tool: ${leaks[0]}`);
}

/** A client that stops reading while 400 MB is broadcast to its room. */
async function stalled(server) {
  const { child, base } = server;
  const [slow, fast] = [connect(base, token(user(1))), connect(base, token(user(2)))];
  for (const c of [slow, fast]) { await c.wait("connected"); c.send({ type: "room:join", projectId: project(1) }); await c.wait("room:joined"); }
  slow.ws._socket.pause();
  const before = rss(child.pid);
  let peak = before, queued = 0;
  for (let i = 0; i < 400; i++) {
    await internal(base, "/internal/broadcast", { projectId: project(1), message: { type: "ai:status", data: "x".repeat(1048576) } });
    fast.received.length = 0;
    if (i % 10 === 0) { peak = Math.max(peak, rss(child.pid)); queued = Math.max(queued, (await stats(base)).queuedBytes); }
  }
  check(queued <= 64 * 1048576, `send queues stayed bounded: at most ${mb(queued)}`);
  check(peak - before < 120 * 1048576, `400 MB to a stalled client raised RSS by ${mb(peak - before)}`);
  let s;
  for (let i = 0; i < 300 && (s = await stats(base)).connections > 1; i++) await sleep(100);
  check(s.connections === 1 && fast.closed === null, "only the stalled client was disconnected");
  slow.ws.terminate(); fast.ws.close();
}

/** A peer that vanished without closing: it answers no pings. */
async function vanished(server) {
  const c = connect(server.base, token(user(1)), { autoPong: false });
  await c.wait("connected");
  const began = Date.now();
  while (c.closed === null && Date.now() - began < 100_000) await sleep(250);
  check(c.closed !== null, `a silent peer was dropped after ${Math.round((Date.now() - began) / 1000)} s`);
}

/** Stopping the server right after an edit must not lose it. */
async function shutdown(server, projects) {
  const c = connect(server.base, token(user(1)));
  await c.wait("connected");
  c.send({ type: "room:join", projectId: project(1) });
  await c.wait("room:joined");
  for (let i = 0; i < 40; i++) await internal(server.base, "/internal/yjs/write", { projectId: project(1), filePath: `f${i}.ts`, operation: "write", content: `last ${i}` });
  const exited = new Promise((r) => server.child.once("exit", (code) => r(code)));
  const began = Date.now();
  server.child.kill("SIGTERM");
  const code = await Promise.race([exited, sleep(10_000).then(() => "still running")]);
  const saved = Array.from({ length: 40 }, (_, i) => { try { return readFileSync(join(projects, project(1), `f${i}.ts`), "utf8") === `last ${i}`; } catch { return false; } });
  check(code === 0 && saved.every(Boolean), `SIGTERM: exit ${code} in ${Date.now() - began} ms, ${saved.filter(Boolean).length}/40 files saved`);
}

const servers = [];
const api = await mockApi(4260);
const drain = setInterval(() => (api.saved.length = 0), 1000);
const launch = async (port, name) => {
  const projects = join(dir, name);
  mkdirSync(projects);
  const server = await start(BINARY, [], port, 4260, projects, { WS_ROOM_GRACE_SECS: "1" });
  servers.push(server);
  return server;
};
try {
  for (let n = 1; n <= PROJECTS; n++) {
    const p = join(dir, "churn", `dddddddd-0000-4000-8000-${n.toString(16).padStart(12, "0")}`, "src");
    mkdirSync(p, { recursive: true });
    writeFileSync(join(p, "app.ts"), "export const a = 1;\n".repeat(500));
  }
  const churnServer = await start(BINARY, [], 4261, 4260, join(dir, "churn"), { WS_ROOM_GRACE_SECS: "1" });
  servers.push(churnServer);
  await Promise.all([
    churn(churnServer),
    launch(4262, "stalled").then(stalled),
    launch(4263, "vanished").then(vanished),
    launch(4264, "shutdown").then((s) => shutdown(s, join(dir, "shutdown"))),
  ]);
} finally {
  clearInterval(drain);
  for (const s of servers) s.child.kill("SIGKILL");
  api.close();
  rmSync(dir, { recursive: true, force: true });
}
console.log(failures.length ? `${failures.length} failure(s)` : "no leaks found");
process.exit(failures.length ? 1 : 0);
