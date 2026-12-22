/**
 * Framework abstraction types.
 *
 * Source of truth: devframeworkPRD/02-framework-abstraction.md
 *   §3   Capability flags
 *   §4.1 Context types
 *   §4.2 Result types
 *   §4.3 The FrameworkAdapter interface
 *
 * Three layers (see PRD §2):
 *   - FrameworkPack: declarative, serializable metadata.
 *   - FrameworkAdapter: executable behavior bound to a pack.
 *   - Template: a frameworkId plus a Record<filePath, content> (defined elsewhere).
 *
 * Adapter instances are singletons. They MUST NOT carry per-project state
 * in instance fields — state lives in Doable (projects.framework_id, etc.).
 * See PRD §4.4.
 */

import type { BuildEventInput } from "../build-events/types.js";

// ─── Capability flags (PRD §3) ───────────────────────────

/**
 * Closed set of boolean features Doable code paths key off.
 *
 * Capabilities are NOT a free-form tag list. Adding one is a typed change;
 * adapters cannot invent capabilities at runtime.
 */
export type Capability =
  | "static-spa"                  // build output is a fully-static SPA
  | "static-export"               // framework can produce a static export
  | "ssr-node"                    // requires a long-lived Node process
  | "ssr-python"                  // long-lived Python (gunicorn / uvicorn)
  | "ssr-ruby"                    // long-lived Ruby (puma / rails server)
  | "mobile-build"                // produces a mobile artifact (ipa/apk/aab)
  | "electron-shell"              // produces a desktop artifact
  | "worker-target"               // Cloudflare/Deno/edge worker target
  | "hmr-supported"               // dev server supports HMR
  | "visual-edit-supported"       // source-map -> DOM mapping is feasible
  | "html-injection-supported"    // proxy may inject <script> into responses
  | "requires-long-lived-process" // production hosting needs a server process
  | "needs-system-runtime"        // requires non-Node runtime on host (python/ruby/jvm)
  | "supports-base-path"          // deploys cleanly under /foo/ subpath
  | "build-emits-static-only";    // every build produces only static files

// ─── Context types (PRD §4.1) ────────────────────────────

/**
 * Common context passed into every adapter method that touches a project.
 */
export interface FrameworkContext {
  projectId: string;
  projectPath: string;        // absolute, e.g. /data/projects/{projectId}
  basePath: string;           // "/" or "/preview/{id}/" — proxy sub-path
  env: Record<string, string>; // resolved user env vars + Doable defaults
  userId?: string;            // for env resolution + audit
  signal?: AbortSignal;       // cancellation
  onProgress?: (message: string) => void; // real-time status updates during install
}

export interface BuildContext extends FrameworkContext {
  target: "preview" | "production";
}

// ─── Result types (PRD §4.2) ─────────────────────────────

export interface InstallResult {
  durationMs: number;
  log: string;
  warnings?: string[];
}

export interface BuildSpec {
  command: string;
  args: string[];
  cwd: string;
  env: Record<string, string>;
  // Where the build artifact lives, relative to projectPath.
  // E.g. "dist" (Vite), ".next" (Next.js), "out" (Next export),
  // ".output/public" (Nuxt), "build" (SvelteKit).
  outputDir: string;
  // Maximum wall time. Default 120_000 if unset.
  timeoutMs?: number;
}

// ─── FrameworkPack (PRD §2) ──────────────────────────────

/**
 * Declarative, serializable metadata about a framework.
 *
 * Held by code paths that never spawn a process (AI file-search, config-lock
 * guard, etc.) so they don't transitively import what does.
 * The matching FrameworkAdapter typically mirrors these values via its
 * `defaults` field.
 */
export interface FrameworkPack {
  readonly id: string;        // e.g. "vite-react", "nextjs-app"
  readonly family: "node" | "python" | "ruby" | "static" | "mobile" | "custom";
  readonly displayName: string;
  readonly capabilities: ReadonlySet<Capability>;
  readonly defaults: {
    requiredFiles: string[];
    criticalFiles: string[];
    listIgnore: string[];
    lockedConfigFiles: string[];
    fallbackTemplateId?: string;
    devReadinessTimeoutMs: number;
    buildTimeoutMs: number;
  };
}

// ─── FrameworkAdapter (PRD §4.3) ─────────────────────────

export interface FrameworkAdapter {
  // ─── Identity ───────────────────────────────────────────────────────
  readonly id: string;        // e.g. "vite-react", "nextjs-app", "nuxt", "django", "expo"
  readonly family: "node" | "python" | "ruby" | "static" | "mobile" | "custom";
  readonly capabilities: ReadonlySet<Capability>;
  readonly displayName: string;

  // ─── Defaults ───────────────────────────────────────────────────────
  // Returned to callers that need declarative shape WITHOUT spawning anything.
  // (Mirrors FrameworkPack — adapters typically import from their pack.)
  readonly defaults: {
    requiredFiles: string[];           // e.g. ["package.json"], or for Vite ["index.html","package.json"]
    criticalFiles: string[];           // subset of requiredFiles — must exist post-scaffold; for SSR could include "next.config.js"
    listIgnore: string[];              // ignore globs for AI file-listing & search
    lockedConfigFiles: string[];       // configs the AI write_file tool may not edit at runtime
    fallbackTemplateId?: string;       // when scaffold called with empty templateFiles
    devReadinessTimeoutMs: number;     // default 90_000
    buildTimeoutMs: number;            // default 120_000
  };

  // ─── Build-tool probe (BUG-PUB-004) ─────────────────────────────────
  // The package whose presence under node_modules/ proves the install was
  // complete enough to run `build()`. Used by the publish builder to decide
  // whether to (re)run install: an existing node_modules/ directory is NOT
  // sufficient evidence that devDependencies are present (e.g. when a prior
  // install ran with NODE_ENV=production), so the builder also probes
  // `node_modules/${requiredBuildTool}/package.json`. If absent, install
  // runs. Vite-react sets "vite"; next-app sets "next"; static/python
  // adapters can leave it undefined (no node_modules required).
  readonly requiredBuildTool?: string;

  // ─── Lifecycle methods ──────────────────────────────────────────────

  // Install dependencies. MUST be idempotent (re-runs on missing node_modules).
  // CONTRACT: returns when install is complete; throws on non-zero exit.
  // DEFAULT IF ABSENT: spawn `npm install --legacy-peer-deps` for `family:"node"`.
  // CALLED BY: services/api/src/deploy/builder.ts.
  install(ctx: FrameworkContext): Promise<InstallResult>;

  // Build the spawn-shape for a one-shot build. Like dev(), this is pure.
  // CONTRACT: when the returned process exits 0, ctx.projectPath/{outputDir}
  // is the deployable artifact.
  // DEFAULT IF ABSENT: throws.
  // CALLED BY: services/api/src/deploy/builder.ts (replaces hardcoded
  // ["vite","build","--outDir","dist"] at line 84 of vite flow brief).
  build(ctx: BuildContext): BuildSpec;

  // Optional structured log parsing. Returns a BuildEventInput for lines the
  // framework emits in a recognizable format; returns null for anything
  // unrecognized so the caller can passthrough as raw.
  // DEFAULT IF ABSENT: caller treats every line as raw passthrough — see PRD §7.
  // CALLED BY: the build log publisher (PRD 05).
  parseLog?(line: string): BuildEventInput | null;
}

// ─── Errors (PRD §4.4) ───────────────────────────────────

/**
 * Closed set of error codes adapters and the registry may throw.
 *
 * UI translation happens in Doable, not in adapters. Callers should match
 * on `code` rather than on `message` text.
 */
export type FrameworkAdapterErrorCode =
  | "missing-required-files"
  | "install-failed"
  | "unsupported-capability"
  | "framework-not-found";

export class FrameworkAdapterError extends Error {
  readonly code: FrameworkAdapterErrorCode;

  constructor(code: FrameworkAdapterErrorCode, message?: string) {
    super(message ?? code);
    this.name = "FrameworkAdapterError";
    this.code = code;
    // Keep the prototype chain intact when transpiled to ES5 targets.
    Object.setPrototypeOf(this, new.target.prototype);
  }
}
