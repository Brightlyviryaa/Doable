// Checks that viewers can follow a project but not change it, and that nobody
// can reach .git or .env through the shared editor.
//   DATABASE_URL=... node crates/rigo-ws/tests/live/access.mjs [--original]
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { ROOT, Y, connect, internal, mockApi, project, sleep, start, token, user } from "./lib.mjs";

const original = process.argv.includes("--original");
const [port, apiPort] = original ? [4471, 4470] : [4481, 4480];
const dir = mkdtempSync(join(tmpdir(), "rigo-access-"));
const root = join(dir, project(1));
mkdirSync(join(root, ".git/hooks"), { recursive: true });
writeFileSync(join(root, "app.ts"), "start\n");
writeFileSync(join(root, ".git/config"), "safe\n");
writeFileSync(join(root, ".env"), "KEY=live-test-value\n");

let failed = 0;
const check = (ok, what) => { console.log(`${ok ? "ok  " : "FAIL"} ${what}`); ok || failed++; };
const api = await mockApi(apiPort);
const { child, base } = original
  ? await start(process.execPath, ["dist/services/ws/src/index.js"], port, apiPort, dir)
  : await start(process.env.RIGO_WS ?? ROOT + "target/release/rigo-ws", [], port, apiPort, dir);

async function join1(n) {
  const c = connect(base, token(user(n)));
  await c.wait("connected");
  c.send({ type: "room:join", projectId: project(1) });
  await c.wait("room:joined");
  c.send({ type: "yjs:sync-request", filePath: "app.ts" });
  const sync = await c.wait((m) => m.type === "yjs:sync-response" && m.filePath === "app.ts");
  c.doc = new Y.Doc();
  Y.applyUpdate(c.doc, Buffer.from(sync.data, "base64"), "remote");
  c.text = c.doc.getMap("files").get("app.ts");
  c.doc.on("update", (u, origin) => origin === "remote" || c.send({ type: "yjs:update", data: Buffer.from(u).toString("base64") }));
  return c;
}

try {
  const member = await join1(1);
  for (const [n, role] of [[4, "workspace viewer"], [5, "project viewer"]]) {
    const viewer = await join1(n);
    check(viewer.text.toString() === readFileSync(join(root, "app.ts"), "utf8"), `${role} can read`);
    member.received.length = 0;
    viewer.text.insert(0, `by ${role} `);
    viewer.send({ type: "visual-edit:select", selector: "#x", boundingRect: {} });
    viewer.send({ type: "visual-edit:style-change", selector: "#x", property: "color", value: "red" });
    viewer.send({ type: "visual-edit:text-change", selector: "#x", newText: "x" });
    viewer.send({ type: "visual-edit:preview-refresh" });
    viewer.send({ type: "chat:send", data: { content: "hi" } });
    await member.wait("chat:message");
    check(!member.received.some((m) => m.type === "yjs:update" || m.type.startsWith("visual-edit")), `${role} cannot send edits to others, but can chat`);
    await sleep(900);
    check(!readFileSync(join(root, "app.ts"), "utf8").includes(role), `${role} cannot change files`);
    viewer.ws.close();
    await sleep(50);
  }
  const before = member.text.toString();
  member.text.insert(0, "by member ");
  await sleep(900);
  check(readFileSync(join(root, "app.ts"), "utf8").startsWith("by member ") && before !== "", "a member can change files");

  for (const filePath of [".git/config", ".git/hooks/post-checkout", ".GIT/config"]) {
    member.send({ type: "yjs:sync-request", filePath });
    await internal(base, "/internal/yjs/write", { projectId: project(1), filePath, operation: "write", content: "evil\n" });
  }
  await sleep(900);
  check(readFileSync(join(root, ".git/config"), "utf8") === "safe\n" && !existsSync(join(root, ".git/hooks/post-checkout")), "nobody can write inside .git");

  member.send({ type: "yjs:sync-request", filePath: ".env" });
  await sleep(300);
  check(!member.received.some((m) => m.data && Buffer.from(m.data, "base64").includes("live-test-value")), "nobody can read .env");
} finally {
  child.kill();
  api.close();
  rmSync(dir, { recursive: true, force: true });
}
console.log(failed ? `${failed} failure(s)` : "access rules hold");
process.exit(failed ? 1 : 0);
