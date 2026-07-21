// Records what the TypeScript package produces, for tests/parity.rs.
// Build the original first: cd packages/dovault && npx tsc --noEmit false
// Then: node crates/rigo-vault/tests/generate-expected.mjs
import { mkdtempSync, readdirSync, readFileSync, writeFileSync, rmSync, realpathSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";

const dist = new URL("../../../packages/dovault/dist/", import.meta.url).href;
const load = (path) => import(dist + path);
const d = await load("index.js");
const { bubblewrapBackend } = await load("backends/bubblewrap-v2.js");
const { systemdBackend } = await load("backends/systemd-v2.js");
const { psrootBackend } = await load("backends/psroot-v2.js");

process.env.PATH = "/usr/bin:/bin";
process.env.LANG = "C.UTF-8";
process.env.NODE_OPTIONS = "--trace-warnings";
delete process.env.DOABLE_PSROOT_PATH;

const limits = [
  { memoryMax: "200M", cpuQuota: "50%", tasksMax: 64 },
  { memoryMax: "1G", cpuQuota: "100%", tasksMax: 512 },
  { memoryMax: "300000K", cpuQuota: "7%", tasksMax: 1 },
];
const backends = {
  systemd: d.SystemdBackend, bubblewrap: d.BubblewrapBackend, "apple-container": d.AppleContainerBackend,
  gvisor: d.GvisorBackend, psroot: d.PsrootBackend, "win-heap": d.WindowsHeapBackend, windows: d.WindowsBackend,
  direct: d.DirectBackend,
};
const args = ["--port", "3100", "a b", "it's", ""];
const wraps = [];
for (const [backend, Backend] of Object.entries(backends)) {
  const b = new Backend();
  for (const l of limits) for (const blockNetwork of [true, false]) for (const jail of [null, "/projects/p 1"]) {
    if (jail && !b.wrapExec) continue;
    // The original leaves the command unquoted in a shell line here.
    if (jail && backend === "bubblewrap") continue;
    const options = { limits: l, blockNetwork, jail };
    const out = jail ? b.wrapExec("vite", args, options) : b.wrapSpawn("vite", args, options);
    if (backend === "windows") out.args = out.args.map((a) => a.endsWith("job-wrapper.ps1") ? "job-wrapper.ps1" : a);
    wraps.push({ backend, limits: l, blockNetwork, jail, command: out.command, args: out.args, env: out.env ?? {} });
  }
}

const base = d.defaultProfile("ai-bash", "/projects/0b1c");
const overrides = [
  {},
  { limits: { memBytes: 1 }, ns: { net: "host" }, timeoutMs: 0 },
  { network: { allow: ["a.example"], deny: [] }, env: { inject: { A: "1" } } },
  {
    user: { uid: 10007, gid: 10007, passwd: { 10007: "project:x:10007:10007:project:/work:/bin/sh" } },
    ns: { net: "egress-allowlist" },
    syscalls: { capsKeep: ["CAP_NET_BIND_SERVICE"], seccompDeny: ["ptrace"] },
    env: { allowlist: ["PATH", "LANG", "MISSING"], inject: { HOME: "/work", PATH: "/usr/local/bin" } },
    fs: {
      readOnlyBinds: [{ host: "/usr", jail: "/usr" }, { host: "/lib64", jail: "/lib64" }],
      tmpfs: [{ jail: "/tmp", sizeBytes: 104857600 }, { jail: "/run", sizeBytes: 0 }],
      procOverlay: { cpuinfo: { cores: 2, modelName: "Synthetic CPU", mhz: 1000 }, loadavg: [0, 0.5, 1], uptimeSec: 1.5, mask: [] },
      etcSynth: { "/etc/passwd": "project:x:10007\n", "/etc/hostname": "project\n" },
      masks: ["/opt/doable", "/home"],
    },
  },
];
const profiles = overrides.map((override) => ({ override, result: d.compileProfileOverrides(base, override) }));

const plans = [];
for (const [i, { result }] of profiles.entries()) {
  for (const b of [bubblewrapBackend, systemdBackend, psrootBackend]) {
    const out = b.buildSpawn(result, "sh", ["-c", "echo hi"], "/unused");
    let files = null;
    if (b.id === "bubblewrap") {
      for (const step of out.preflight) await step.run();
      const dir = out.argv.find((a) => a.includes("doable-bwrap-synth-")).replace(/\/[^/]*$/, "");
      files = Object.fromEntries(readdirSync(dir).sort().map((f) => [f, readFileSync(join(dir, f), "utf8")]));
      for (const step of out.teardown) await step.run();
      out.argv = out.argv.map((a) => a.startsWith(dir) ? "SYNTH/" + a.slice(dir.length + 1) : a);
    }
    plans.push({ backend: b.id, profile: i, argv: out.argv, env: out.env, files });
  }
}

const locks = [];
for (const framework of [null, "vite-react", "nextjs-app", "nuxt", "sveltekit", "astro"]) {
  const dir = mkdtempSync(join(realpathSync(tmpdir()), "guard-"));
  const before = ["vite.config.js", ".postcssrc", "next.config.mjs", "svelte.config.ts", "astro.config.js", "nuxt.config.js", "tailwind.config.cjs", "app.ts"];
  for (const f of before) writeFileSync(join(dir, f), "x");
  const guard = new d.ConfigGuard({ templates: { "custom.config.js": "safe" }, extraLockedFiles: ["extra.lock"] });
  const modified = await guard.lock(dir, framework ?? undefined);
  const after = Object.fromEntries(readdirSync(dir).sort().map((f) => [f, readFileSync(join(dir, f), "utf8")]));
  rmSync(dir, { recursive: true });
  locks.push({ framework, before, modified, after, lockedFileNames: guard.lockedFileNames });
}

const proj = "/projects/none";
const jailFlags = [[], ["/shared/a", "/shared/../b"]].flatMap((readOnlyPaths) => [true, false].map((allowChildProcess) => {
  const flags = new d.ProcessJail().buildFlags({ jail: "/projects/x/../p", readOnlyPaths, allowChildProcess });
  const node = process.execPath.replace(/\/[^/]*$/, "");
  return { readOnlyPaths, allowChildProcess, flags: flags.map((f) => f.replace(tmpdir(), "TMP").replace(node, "NODE")) };
}));

writeFileSync(new URL("expected.json", import.meta.url), JSON.stringify({ wraps, base, profiles, plans, locks, jailFlags }, null, 1) + "\n");
console.log(`${wraps.length} wraps, ${profiles.length} profiles, ${plans.length} plans, ${locks.length} locks`);
