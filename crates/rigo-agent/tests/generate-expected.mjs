// Records what the TypeScript code decides, for tests/parity.rs.
// Needs the workspace's typescript: pnpm install --filter docore --ignore-scripts
// Then: node crates/rigo-agent/tests/generate-expected.mjs
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { pathToFileURL } from "node:url";

const repo = new URL("../../../", import.meta.url).pathname;
const store = join(repo, "node_modules/.pnpm");
const tsDir = readdirSync(store).find((name) => name.startsWith("typescript@"));
const ts = createRequire(import.meta.url)(join(store, tsDir, "node_modules/typescript"));
const out = mkdtempSync(join(tmpdir(), "rigo-agent-"));
const compile = (from, to, edit = (text) => text) => {
  const { outputText } = ts.transpileModule(edit(readFileSync(join(repo, from), "utf8")), {
    compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 },
  });
  mkdirSync(dirname(join(out, to)), { recursive: true });
  writeFileSync(join(out, to), outputText);
  return pathToFileURL(join(out, to)).href;
};
writeFileSync(join(out, "package.json"), '{"type":"module"}');
for (const file of ["admin", "defaults", "merge", "persistence", "store", "types"]) {
  compile(`packages/docore/src/policy/${file}.ts`, `policy/${file}.js`);
}
const { createPolicySandbox } = await import(compile("packages/docore/src/sandbox.ts", "sandbox.js"));
const { PolicyStore } = await import(join(out, "policy/store.js"));
const { POLICY_DEFAULTS } = await import(join(out, "policy/defaults.js"));

// The engine with a pool that only remembers the options it was given.
let options;
globalThis.FakePool = class {
  async start() {}
  async stop() {}
  async createEngine(given) {
    options = given;
    return { async connect() {}, async setMode() {}, async disconnectSession() {}, sessionId: "s" };
  }
};
const { CopilotEngine } = await import(compile(
  "services/api/src/ai/providers/copilot-engine.ts", "engine.js",
  (text) => text.replace(/^import \{ DoCorePool.*$/m, "const DoCorePool = globalThis.FakePool;"),
));
console.log = () => {};

const root = "/projects/p1";
const shell = (fullCommandText, identifiers = [fullCommandText], possiblePaths = []) => ({
  kind: "shell", fullCommandText, commands: identifiers.map((identifier) => ({ identifier })), possiblePaths,
});
const requests = [
  { kind: "write", fileName: `${root}/src/App.tsx`, newFileContents: "x" },
  { kind: "write", fileName: `${root}/a/../../p2/x.ts` },
  { kind: "write", fileName: `${root}2/x.ts` },
  { kind: "write", fileName: "/etc/passwd" },
  { kind: "write", fileName: "src/App.tsx" },
  { kind: "write", fileName: "" },
  { kind: "write" },
  { kind: "write", fileName: `${root}/run.sh`, newFileContents: "12345678901" },
  { kind: "write", fileName: `${root}/Dockerfile`, newFileContents: "1234567890" },
  { kind: "write", fileName: `${root}/logo.PNG` },
  { kind: "write", fileName: `${root}/.env` },
  { kind: "read", path: root },
  { kind: "read", path: `${root}/src/App.tsx` },
  { kind: "read", path: "/shared/data/index.d.ts" },
  { kind: "read", path: "/shared/database" },
  { kind: "read", path: "/etc/hosts" },
  { kind: "read", path: "" },
  { kind: "read" },
  shell("npm install react"),
  shell("/usr/local/bin/NPM run build"),
  shell("npm test && rm -rf dist", ["npm test", "rm -rf dist"]),
  shell("sudo npm i"),
  shell("curl https://example.com"),
  shell("frobnicate --all"),
  shell(`ls ${root}/src`, ["ls"], [`${root}/src`]),
  shell("cat /shared/data/index.d.ts", ["cat"], ["/shared/data/index.d.ts"]),
  shell("cat /opt/secret", ["cat"], ["/opt/secret"]),
  shell("cat src/a.ts", ["cat"], ["src/a.ts"]),
  shell("cat ../p2/x"),
  shell("cat ~/x"),
  shell("cat /ETC/passwd"),
  shell("echo $home"),
  shell("echo $(id)"),
  shell("echo `id`"),
  shell("echo x > /x"),
  shell("echo x >  .. "),
  shell("type c:\\windows\\system32\\x"),
  shell("deploy now"),
  { kind: "url", url: "https://registry.npmjs.org/react" },
  { kind: "url", url: "http://LOCALHOST:3000" },
  { kind: "url", url: "" },
  { kind: "url" },
  { kind: "mcp", serverName: "files", toolName: "read" },
  { kind: "mcp", serverName: "files", toolName: "delete" },
  { kind: "mcp", serverName: "mail", toolName: "send" },
  { kind: "mcp" },
  { kind: "custom-tool", toolName: "create_file" },
  { kind: "custom-tool", toolName: "deploy_preview" },
  { kind: "custom-tool" },
  { kind: "memory" },
  { kind: "hook" },
];
const extend = (add, remove) => ({ mode: "extend", ...(add && { add }), ...(remove && { remove }) });
const policies = [
  [{}, {}],
  [{ "sandbox.customTools.enabled": true }, {}],
  [{}, { "user.suspended": true }],
  [{ "user.suspended": true }, { "user.suspended": false }],
  [{ "sandbox.paths.readOnlyRoots": ["/shared/data/"] }, {}],
  [{ "sandbox.paths.readOnlyRoots": ["/nowhere"] }, { "sandbox.paths.readOnlyRoots": extend(["/shared/data"]) }],
  [{}, { "sandbox.commands.allowed": extend(["Frobnicate", "deploy now"], ["NPM"]) }],
  [{}, { "sandbox.commands.blocked": { mode: "replace", values: ["ls"] }, "sandbox.commands.allowed": extend(["curl", "sudo", "rm"]) }],
  [{}, { "sandbox.commands.blocked": { mode: "replace" }, "sandbox.commands.allowed": ["curl", "Sudo", "rm", "npm"], "sandbox.commands.blockNetwork": false }],
  [{ "sandbox.commands.blockAll": true, "sandbox.urls.blockAll": true }, {}],
  [{ "sandbox.commands.blockAll": true }, { "sandbox.commands.blockAll": false, "sandbox.paths.traversalPatterns": [] }],
  [{ "sandbox.files.maxWriteBytes": 10 }, { "sandbox.files.blockedExtensions": [".sh"] }],
  [{ "sandbox.files.maxWriteBytes": 0 }, { "sandbox.files.allowedExtensions": [".tsx", ".png"] }],
  [{ "sandbox.urls.allowlist": ["^https?://localhost(:\\d+)?", "npmjs\\.org"] }, { "sandbox.urls.denylist": ["REGISTRY\\."] }],
  [{ "sandbox.mcp.enabled": true }, { "sandbox.mcp.blockedTools": ["files/delete", "send"] }],
  [{ "sandbox.mcp.enabled": true, "sandbox.mcp.allowedServers": ["files"] }, {}],
  [{ "sandbox.customTools.enabled": true, "sandbox.customTools.allowed": ["create_file"] }, {}],
  [{ "sandbox.rateLimit.commandsPerMinute": 0, "sandbox.rateLimit.writesPerMinute": 0 }, {}],
  [{ "audit.log.permissions": false }, {}],
];
const sandbox = [];
for (const [global, user] of policies) {
  const store = new PolicyStore({ autoSave: false });
  for (const [key, value] of Object.entries(global)) store.setGlobal(key, value);
  for (const [key, value] of Object.entries(user)) store.setUser("u1", key, value);
  const results = [];
  for (const request of requests) {
    const audit = [];
    const handler = createPolicySandbox("u1", root, store, (entry) => audit.push(entry));
    const { kind, feedback } = await handler(request);
    results.push({ approved: kind === "approved", feedback, audited: audit.length, reason: audit[0]?.reason, kind: audit[0]?.kind });
  }
  sandbox.push({ global, user, results });
}

const limited = [];
{
  const store = new PolicyStore({ autoSave: false });
  store.setGlobal("sandbox.rateLimit.commandsPerMinute", 3);
  store.setGlobal("sandbox.rateLimit.writesPerMinute", 2);
  const handler = createPolicySandbox("u1", root, store);
  for (const request of [requests[0], requests[3], requests[0], requests[0], ...Array(5).fill(shell("ls"))]) {
    limited.push({ request, feedback: (await handler(request)).feedback });
  }
}

const calls = [];
const paths = [
  "/app", "/app/", "/app/index.css", "index.css", "./src/App.tsx", "app/src/a.tsx", "app/", "app", "app//x", "./app/x",
  `${root}/x`, "/etc/passwd", "src\\a.ts", "\\app\\a.ts", "\\\\srv\\x", ".//x", "../x", "", "/apple/x",
];
for (const tool of ["create_file", "view", "edit", "bash", "list_files"]) for (const path of paths) calls.push([tool, { path }]);
calls.push(["create", {}], ["create", { path: 1 }], ["create", null], ["create", "x"]);
for (const command of [
  "cat > a.txt", "CAT>a", "cat a.txt", "node <<EOF", "node << 'eof'", "echo x > src/a", "echo x >./a", "echo x > a", "npm test",
]) calls.push(["bash", { command }]);
calls.push(["bash", {}], ["bash", null], ["powershell", { command: "cat > a" }]);
const stores = [
  "localStorage.setItem('todos', JSON.stringify(todos))", "sessionStorage.setItem( key,\n JSON.stringify(x))",
  "localStorage.setItem('theme', 'dark')", "import { PGlite } from '@electric-sql/pglite'", "new  PGlite ()", "db.query(sql)",
];
for (const text of stores) {
  calls.push(["create_file", { path: "a.ts", content: text }], ["edit_file", { path: "a.ts", new_str: text }]);
  calls.push(["multi_edit", { edits: [text] }], ["multi_edit", { edits: [{ a: [text] }] }], ["read_file", { x: text }]);
}
for (const tool of ["view", "grep", "create_plan", "write", "web_fetch", "task"]) calls.push([tool, { path: "/app/a" }]);

const hooks = [];
for (const mode of ["interactive", "plan"]) for (const appDb of ["1", "0"]) {
  process.env.DOABLE_APP_DB_ENABLED = appDb;
  const engine = new CopilotEngine();
  await engine.start();
  await engine.createSession({ workingDirectory: `${root}/` });
  await engine.setSessionMode("s", mode);
  for (const [toolName, toolArgs] of calls) {
    const result = await options.sessionConfig.hooks.onPreToolUse({ toolName, toolArgs });
    hooks.push({
      mode, appDb: appDb === "1", toolName, toolArgs,
      denied: result?.permissionDecisionReason ?? null, modifiedArgs: result?.modifiedArgs ?? null,
    });
  }
}

writeFileSync(new URL("expected.json", import.meta.url), JSON.stringify({
  root, defaults: POLICY_DEFAULTS, requests, sandbox, limited, hooks,
}));
rmSync(out, { recursive: true });
process.stdout.write(`${sandbox.length * requests.length} decisions, ${hooks.length} hook calls\n`);
