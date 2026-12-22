// What is not ported to Rust yet. Only rigo-api (crates/rigo-api) asks this
// server, and starts it.

// Tracing must initialize BEFORE any other instrumented module so the OTel
// SDK can register its global providers and the kill-switch (TRACING_LEVEL=off)
// can short-circuit with zero overhead.
import { initTracing } from "./tracing/instrumentation.js";
initTracing({ serviceName: "doable-api" });

// Warn if .env is group/world-readable in production (non-fatal).
import { checkEnvFilePerms } from "@doable/shared/security/env-perms-check.js";
checkEnvFilePerms();

// Fail-closed at boot if DOABLE_KEK is missing/malformed. Without this guard
// the API would start fine and only 500 on the first MFA enroll / KEK-decrypt
// path — exactly the R10 evidence from 2026-05-14. Eagerly calling loadKek()
// surfaces "not set", "not valid base64", and "wrong length" at startup
// instead of in user-facing requests. Skipped in test (loadKek auto-generates
// an ephemeral KEK when NODE_ENV=test).
if (process.env.NODE_ENV !== "test") {
  const { loadKek } = await import("./lib/envelope-crypto.js");
  try {
    loadKek();
  } catch (e) {
    console.error(`[api] FATAL: ${(e as Error).message}`);
    console.error(
      "[api] Generate one with: openssl rand -base64 32 → DOABLE_KEK=... in services/api/.env",
    );
    process.exit(1);
  }
}

// Register framework adapters into the process-wide registry BEFORE any
// module that resolves a framework by id is imported. Idempotent.
import { initFrameworks } from "./frameworks/init.js";
import { startDataPoolSweeper } from "./data-worker/pool.js";
import { DOABLE_APP_DB_ENABLED } from "./data-worker/config.js";
initFrameworks();
// Per-app DB worker pool idle reaper (PRD per-app-db 07). No-op unless enabled.
if (DOABLE_APP_DB_ENABLED) startDataPoolSweeper();

// Per-app runtime supervisor (Phase 5 — PRD 06 §4.4). Subscribes to
// systemd journal so project_runtime.state reflects real unit health.
// No-op on Windows/macOS dev hosts.
import { startSupervisor, startHealthCheckLoop, startIdleDetection } from "./runtime/supervisor.js";
const _supervisor = startSupervisor();
const _healthLoop = startHealthCheckLoop();
const _idleDetector = startIdleDetection();

import { rm } from "node:fs/promises";
import { serve } from "@hono/node-server";
import { Hono } from "hono";
import { seedAiProviderFromEnv } from "./lib/seedAiProviderFromEnv.js";
import { sql } from "./db/index.js";
import { getProjectPath } from "./ai/project-files.js";
import { clearBuffer } from "./build-events/index.js";
import { watchEnabledFrameworks } from "./frameworks/enabled.js";
import { invalidateTanStackStartCache } from "./projects/detect-tanstack-start.js";
import { internalRoutes } from "./routes/internal.js";
import { sandboxBootProbe } from "./sandbox/boot-probe.js";
import { getThumbnailPath } from "./thumbnails/capture.js";
import { tracingMiddleware } from "./tracing/middleware.js";
import { startTracingRetention } from "./tracing/retention.js";

// A connection that ends must not end this program.
process.on("uncaughtException", (err: NodeJS.ErrnoException) => {
  if (err.code === "ECONNRESET" || err.code === "ECONNREFUSED" || err.code === "EPIPE") {
    console.warn(`[api] swallowed async socket error: ${err.code} — ${err.message}`);
    return;
  }
  // A program that is missing should never kill the API.
  if (err.code === "ENOENT" && err.syscall?.startsWith("spawn")) {
    console.error(`[api] swallowed spawn ENOENT: ${err.message} — path: ${err.path}`);
    return;
  }
  // Any other uncaught exception is a real bug — rethrow so the process
  // crashes fast and tsx watch spawns a fresh one.
  console.error("[api] FATAL uncaught exception:", err);
  throw err;
});
process.on("unhandledRejection", (reason) => {
  const err = reason as NodeJS.ErrnoException | undefined;
  if (err?.code === "ECONNRESET" || err?.code === "ECONNREFUSED" || err?.code === "EPIPE") {
    console.warn(`[api] swallowed async rejection: ${err.code} — ${err.message}`);
    return;
  }
  console.error("[api] unhandled rejection:", reason);
});

async function ensureProjectFilesTableExists(): Promise<void> {
  // Probe first so we don't issue CREATE under the runtime role
  // (doable_app — see deployment/docker/02-roles.sh) which would 42501.
  // The table itself is owned by the migrate role via migration 075.
  const probe = await sql<{ exists: boolean }[]>`
    SELECT EXISTS (
      SELECT 1 FROM information_schema.tables
       WHERE table_schema = 'public' AND table_name = 'project_files'
    ) AS exists
  `;
  if (probe[0]?.exists) return;

  await sql`
    CREATE TABLE IF NOT EXISTS project_files (
      id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
      project_id UUID NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
      file_path TEXT NOT NULL,
      content TEXT NOT NULL DEFAULT '',
      created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
      updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
      UNIQUE(project_id, file_path)
    )
  `;

  await sql`
    CREATE INDEX IF NOT EXISTS idx_project_files_project_id
    ON project_files(project_id)
  `;
}

// ─── Sandbox boot probe (PRD ch 10 — observability) ────────
// Logs the resolved sandbox matrix and fail-closes in prod/staging
// when no isolating backend is available. In dev/off the throw is
// caught so local devs without bubblewrap/psroot can still boot.
const _hardening = (process.env.DOABLE_HARDENING_LEVEL ?? "dev").trim().toLowerCase();
if (_hardening === "prod" || _hardening === "staging") {
  await sandboxBootProbe();
} else {
  try {
    await sandboxBootProbe();
  } catch (err) {
    console.warn(
      `[sandbox] WARNING: boot probe threw in dev/off mode: ${
        err instanceof Error ? err.message : String(err)
      }`,
    );
  }
}

const app = new Hono({ strict: false });
app.use("*", tracingMiddleware);
app.route("/internal", internalRoutes);

const port = parseInt(process.env.API_NODE_PORT ?? "", 10);
const host = "127.0.0.1";
if (!Number.isInteger(port)) {
  console.error("[api] FATAL: API_NODE_PORT is not set. Start the API with rigo-api, e.g. `pnpm dev:api`.");
  process.exit(1);
}
// rigo-api stops this process group when it stops. If it was killed, do that here,
// or this server would keep running with nobody asking it anything.
const gateway = parseInt(process.env.API_GATEWAY_PID ?? "", 10);
if (Number.isInteger(gateway)) {
  setInterval(() => {
    try {
      process.kill(gateway, 0);
    } catch {
      process.kill(0, "SIGTERM");
    }
  }, 1000).unref();
}

console.log(`Doable API starting on ${host}:${port}`);

await ensureProjectFilesTableExists().catch((err) => {
  console.warn("[startup] ensure project_files table failed:", err);
});

await watchEnabledFrameworks();

// rigo-api says when a project got other files, for example from GitHub.
sql.listen("project_context", (project) => {
  invalidateTanStackStartCache(getProjectPath(project));
}).catch((err: unknown) => {
  console.warn("[startup] cannot listen for changed projects:", err);
});
// It also removes the files of a deleted project.
sql.listen("project_deleted", async (project) => {
  invalidateTanStackStartCache(getProjectPath(project));
  clearBuffer(project);
  await rm(getThumbnailPath(project), { force: true }).catch(() => {});
}).catch((err: unknown) => {
  console.warn("[startup] cannot listen for deleted projects:", err);
});

// Bootstrap the setup wizard from env vars when the admin exported a key
// before starting the API (e.g. MINIMAX_API_KEY=... docker compose up). Never
// overwrites an existing platform_config.setup.ai_provider_key.
void seedAiProviderFromEnv();

// Daily retention sweep for spans/trace_logs/traces. No-op when no
// data exists yet (e.g. before migration 053 applied).
startTracingRetention();

serve({ fetch: app.fetch, port, hostname: host });

// ─── Graceful Shutdown ──────────────────────────────────────
async function gracefulShutdown(signal: string): Promise<void> {
  console.log(`[Server] ${signal} received, shutting down...`);
  try {
    const { shutdownDataPool } = await import("./data-worker/pool.js");
    await shutdownDataPool();
  } catch (err) {
    console.error("[Server] Error during shutdown:", err);
  }
  process.exit(0);
}

process.on("SIGTERM", () => { void gracefulShutdown("SIGTERM"); });
process.on("SIGINT", () => { void gracefulShutdown("SIGINT"); });
