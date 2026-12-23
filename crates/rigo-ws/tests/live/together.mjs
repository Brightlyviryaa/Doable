// What is said over WebSocket is saved by the real API, and it is there after
// reconnecting. DATABASE_URL must be a migrated database; the contents of its
// users table and all that depends on it are deleted.
//   cargo build --release -p rigo-ws -p rigo-api
//   DATABASE_URL=... node crates/rigo-ws/tests/live/together.mjs
import { spawn } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { INTERNAL, ROOT, SECRET, connect, sleep, start, token } from "./lib.mjs";

const PROJECT = "20000000-0000-4000-8000-000000000001";
const [ANI, BUDI] = ["a", "b"].map((last) => `00000000-0000-4000-8000-00000000000${last}`);
const COMMENT = "e0000000-0000-4000-8000-000000000001";
const seed = readFileSync(join(ROOT, "crates/rigo-api/tests/seed.sql"), "utf8");
const psql = spawn("psql", ["-q", "-v", "ON_ERROR_STOP=1", process.env.DATABASE_URL], { stdio: ["pipe", "ignore", "inherit"] });
psql.stdin.end(seed);
if (await new Promise((done) => psql.on("close", done))) throw new Error("cannot fill the database");

let failed = false;
const check = (good, what) => {
  failed ||= !good;
  console.log(`${good ? "ok  " : "FAIL"} ${what}`);
};

const dir = mkdtempSync(join(tmpdir(), "rigo-together-"));
const api = spawn(join(ROOT, "target/release/rigo-api"), [], {
  stdio: ["ignore", "ignore", "inherit"],
  env: {
    PATH: process.env.PATH, HOME: process.env.HOME, DATABASE_URL: process.env.DATABASE_URL, RUST_LOG: "warn",
    JWT_SECRET: SECRET, INTERNAL_SECRET: INTERNAL, API_PORT: "4971", WS_INTERNAL_URL: "http://127.0.0.1:4972",
    DOABLE_KEK: Buffer.alloc(32, 7).toString("base64"), ENCRYPTION_KEY: "only for this test", PROJECTS_ROOT: dir,
  },
});
const answers = () => fetch("http://127.0.0.1:4971/health").then((answer) => answer.ok, () => false);
for (let i = 0; i < 200 && !(await answers()); i++) await sleep(100);
const { child, base } = await start(join(ROOT, "target/release/rigo-ws"), [], 4972, 4971, dir);
const get = async (path, user) => {
  const answer = await fetch(`http://127.0.0.1:4971${path}/${PROJECT}`, { headers: { Authorization: `Bearer ${token(user)}` } });
  return [answer.status, (await answer.json()).data];
};
const join_ = async () => {
  const client = connect(base, token(ANI));
  await client.wait("connected").catch(() => {});
  client.send({ type: "room:join", projectId: PROJECT });
  return [client, await client.wait("chat:history")];
};
try {
  const [client] = await join_();
  client.send({ type: "chat:send", data: { content: "halo 😀" } });
  client.send({
    type: "design-comment:add",
    data: { id: COMMENT, xPercent: 42.5, yPercent: 100, selector: null, pagePath: "/", content: "di sini", parentId: null },
  });
  await sleep(700);
  const [, chat] = await get("/team-chat", ANI);
  check(chat?.length === 1 && chat[0].content === "halo 😀" && chat[0].user_id === ANI, "a chat message is saved");
  const [, comments] = await get("/design-comments", ANI);
  check(comments?.length === 1 && comments[0].id === COMMENT && comments[0].content === "di sini", "a comment is saved");
  check((await get("/team-chat", BUDI))[0] === 404, "others cannot read them");

  // A message sent to the API reaches those who are connected.
  await fetch(`http://127.0.0.1:4971/team-chat/${PROJECT}`, {
    method: "POST",
    headers: { Authorization: `Bearer ${token(ANI)}`, "Content-Type": "application/json" },
    body: JSON.stringify({ content: "dari API" }),
  });
  const heard = await client.wait((m) => JSON.stringify(m).includes("dari API")).catch(() => null);
  check(heard, "a message sent to the API is heard over WebSocket");
  client.ws.close();
  await sleep(200);
  const [again, history] = await join_();
  check(JSON.stringify(history).includes("halo 😀"), "it is in the history after reconnecting");
  again.ws.close();
} finally {
  child.kill();
  api.kill();
  rmSync(dir, { recursive: true });
}
process.exit(failed ? 1 : 0);
