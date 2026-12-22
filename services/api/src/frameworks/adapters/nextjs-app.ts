/**
 * Next.js (App Router) framework adapter.
 *
 * Per devframeworkPRD/02-framework-abstraction.md §8.2 and PRD 06's
 * `process` runtime kind. Targets `output: "standalone"` so deploy can
 * produce a self-contained server bundle for the runtime supervisor.
 *
 * Behaviour summary (consult `defaults` for static metadata):
 *   - build: `next build`                            -> `.next/standalone/`
 * The dev server of a preview: crates/rigo-api/src/preview.
 */

import { spawn } from "node:child_process";

import type { BuildContext, BuildSpec, FrameworkAdapter, FrameworkContext, InstallResult } from "../types.js";

// ─── Constants ───────────────────────────────────────────

const INSTALL_TIMEOUT_MS = 240_000;

// ─── Helpers ─────────────────────────────────────────────

function runNpmInstall(ctx: FrameworkContext): Promise<InstallResult> {
  return new Promise<InstallResult>((resolve, reject) => {
    const start = Date.now();
    const child = spawn("npm", ["install", "--legacy-peer-deps", "--include=dev"], {
      cwd: ctx.projectPath,
      shell: true,
      stdio: "pipe",
      // BUG-PUB-004: force NODE_ENV=development for install spawn so npm doesn't
      // silently --omit=dev when the API itself runs as NODE_ENV=production.
      // Without this, devDeps like next, typescript, @types/* are skipped and
      // the subsequent `next build` fails resolving its own config imports.
      env: { ...process.env, ...ctx.env, FORCE_COLOR: "0", NODE_ENV: "development" },
    });

    let log = "";
    child.stdout?.on("data", (d: Buffer) => { log += d.toString(); });
    child.stderr?.on("data", (d: Buffer) => { log += d.toString(); });

    const timer = setTimeout(() => {
      try {
        if (process.platform === "win32" && child.pid) {
          spawn("taskkill", ["/pid", String(child.pid), "/T", "/F"], { shell: false });
        } else {
          child.kill("SIGTERM");
        }
      } catch { /* ignore */ }
    }, INSTALL_TIMEOUT_MS);

    if (ctx.signal) {
      ctx.signal.addEventListener("abort", () => {
        clearTimeout(timer);
        try { child.kill("SIGTERM"); } catch { /* ignore */ }
        reject(new Error("install aborted"));
      });
    }

    child.on("error", (err) => {
      clearTimeout(timer);
      reject(err);
    });
    child.on("close", (code) => {
      clearTimeout(timer);
      if (code === 0) {
        resolve({ durationMs: Date.now() - start, log });
      } else {
        reject(new Error(`npm install exited with code ${code}\n${log.slice(-2000)}`));
      }
    });
  });
}

// ─── Adapter ─────────────────────────────────────────────

export const nextjsAppAdapter: FrameworkAdapter = {
  id: "nextjs-app",
  family: "node",
  displayName: "Next.js (App Router)",
  // BUG-PUB-004: see vite-react adapter — probed by deploy/builder.ts to
  // detect a partial node_modules (production-only install) and re-run
  // install before `next build` runs.
  requiredBuildTool: "next",
  capabilities: new Set([
    "ssr-node",
    "hmr-supported",
    "supports-base-path",
    "html-injection-supported",
    "requires-long-lived-process",
    // Visual-edit is enabled via a Babel plugin that rigo-api adds.
    // Trade-off: adding .babelrc.json switches Next.js from SWC (Rust-native,
    // fast) to Babel (JS-native, slower) for the project. Users may delete
    // .babelrc.json to revert to SWC at the cost of losing click-to-edit.
    "visual-edit-supported",
  ]),

  defaults: {
    requiredFiles: ["package.json"],
    criticalFiles: ["package.json", "next.config.ts"],
    listIgnore: [".next", "out", "node_modules", ".git"],
    lockedConfigFiles: [
      "next.config.js",
      "next.config.mjs",
      "next.config.ts",
      "postcss.config.js",
      "postcss.config.mjs",
    ],
    fallbackTemplateId: "nextjs-blank",
    devReadinessTimeoutMs: 120_000,
    buildTimeoutMs: 240_000,
  },

  install(ctx: FrameworkContext): Promise<InstallResult> {
    return runNpmInstall(ctx);
  },

  build(ctx: BuildContext): BuildSpec {
    return {
      command: "npx",
      args: ["next", "build"],
      cwd: ctx.projectPath,
      env: {
        ...ctx.env,
        NODE_ENV: "production",
        NEXT_TELEMETRY_DISABLED: "1",
      },
      // Standalone mode produces a self-contained server bundle the
      // production runtime supervisor (PRD 06) can serve via
      // `node .next/standalone/server.js`.
      outputDir: ".next",
      timeoutMs: 240_000,
    };
  },

  parseLog(line: string) {
    const lower = line.toLowerCase();
    if (lower.includes("error")) {
      return { type: "build_error" as const, data: { message: line.trim() } };
    }
    if (lower.includes("warning")) {
      return { type: "build_warning" as const, data: { message: line.trim() } };
    }
    return null;
  },
};
