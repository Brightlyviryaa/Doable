import { Hono } from "hono";
import { sql } from "../db/index.js";
import { authMiddleware, type AuthEnv } from "../middleware/auth.js";
import { platformAdminMiddleware } from "../middleware/platform-admin.js";
import { getCopilotManager } from "../ai/providers/copilot-manager.js";
import { getChatSessionsSnapshot } from "./chat/index.js";
import { getDevServersSnapshot } from "../projects/dev-server-core.js";
import { readFile } from "node:fs/promises";

export const adminOpsRoutes = new Hono<AuthEnv>({ strict: false });

adminOpsRoutes.use("*", authMiddleware);
adminOpsRoutes.use("*", platformAdminMiddleware);

// ─── Git Migration ─────────────────────────────────────────
adminOpsRoutes.post("/migrate-to-git", async (c) => {
  try {
    const { migrateAllProjects } = await import("../git/migrate.js");
    const result = await migrateAllProjects();
    return c.json({ data: result });
  } catch (err) {
    const message = err instanceof Error ? err.message : "Unknown error";
    return c.json({ error: "Migration failed", message }, 500);
  }
});

// ─── Thumbnail Management ─────────────────────────────────

adminOpsRoutes.post("/thumbnails/generate-missing", async (c) => {
  try {
    const { captureProjectThumbnail, thumbnailExists } = await import("../thumbnails/capture.js");
    const apiPort = parseInt(process.env.API_PORT ?? "4000", 10);

    const projects = await sql<{ id: string; name: string; thumbnail_url: string | null }[]>`
      SELECT id, name, thumbnail_url FROM projects ORDER BY updated_at DESC
    `;

    const missing: { id: string; name: string }[] = [];
    for (const p of projects) {
      if (!thumbnailExists(p.id)) {
        missing.push({ id: p.id, name: p.name });
      }
    }

    if (missing.length === 0) {
      return c.json({ data: { total: projects.length, missing: 0, queued: 0, message: "All projects already have thumbnails" } });
    }

    const queued = missing.length;

    (async () => {
      for (const project of missing) {
        const previewUrl = `http://127.0.0.1:${apiPort}/preview/${project.id}/`;
        try {
          const filePath = await captureProjectThumbnail(project.id, previewUrl, {
            retries: 3,
            retryDelayMs: 5000,
            triggeredBy: "admin" as const,
          });
          if (filePath) {
            const thumbnailUrl = `/thumbnails/${project.id}.png`;
            await sql`UPDATE projects SET thumbnail_url = ${thumbnailUrl}, updated_at = NOW() WHERE id = ${project.id}`;
          }
        } catch (e) {
          console.warn(`[Thumbnail Admin] Failed for ${project.id}:`, e);
        }
      }
      console.log(`[Thumbnail Admin] Finished generating ${queued} missing thumbnails`);
    })();

    return c.json({ data: { total: projects.length, missing: queued, queued, message: `Generating ${queued} missing thumbnails in background` } });
  } catch (err) {
    const message = err instanceof Error ? err.message : "Unknown error";
    return c.json({ error: "Failed to generate thumbnails", message }, 500);
  }
});

// ─── Copilot Sessions Monitoring ─────────────────────────────

adminOpsRoutes.get("/copilot-sessions", async (c) => {
  const manager = getCopilotManager();
  const poolSnapshot = manager.getPoolSnapshot();
  const chatSessions = getChatSessionsSnapshot();
  const mem = process.memoryUsage();

  const uuidRe = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
  const projectIds = [...new Set(poolSnapshot.map((e) => e.projectId))].filter((id) => uuidRe.test(id));
  let projectNames: Record<string, string> = {};
  if (projectIds.length > 0) {
    const rows = await sql<{ id: string; name: string }[]>`
      SELECT id, name FROM projects WHERE id = ANY(${projectIds})
    `;
    projectNames = Object.fromEntries(rows.map((r) => [r.id, r.name]));
  }

  const engines = poolSnapshot.map((e) => ({
    ...e,
    projectName: projectNames[e.projectId] ?? null,
    chatSessions: chatSessions.filter((s) => s.projectId === e.projectId),
  }));

  return c.json({
    data: {
      engines,
      poolSize: manager.poolSize,
      maxEngines: 20,
      processMemory: {
        rss: mem.rss,
        heapUsed: mem.heapUsed,
        heapTotal: mem.heapTotal,
        external: mem.external,
      },
      uptime: process.uptime(),
    },
  });
});

adminOpsRoutes.delete("/copilot-sessions/:projectId", async (c) => {
  const projectId = c.req.param("projectId");
  const manager = getCopilotManager();
  await manager.evictEngine(projectId);
  return c.json({ data: { projectId, terminated: true } });
});

adminOpsRoutes.delete("/copilot-sessions", async (c) => {
  const manager = getCopilotManager();
  const count = manager.poolSize;
  await manager.stopAll();
  return c.json({ data: { terminated: count } });
});

// ─── Dev-server instances (in-memory) ─────────────────────
// Vite dev-servers run for the editor preview. They live in the
// in-memory `servers` map (services/api/src/projects/dev-server-core.ts)
// — not in project_runtime. This endpoint joins the snapshot with
// project metadata for the admin view.
adminOpsRoutes.get("/dev-servers", async (c) => {
  const snap = getDevServersSnapshot();
  if (snap.length === 0) {
    return c.json({ data: { servers: [], summary: { total: 0, alive: 0, ready: 0 } } });
  }

  const ids = snap.map((s) => s.projectId);
  const meta = await sql<{
    project_id: string;
    project_name: string;
    project_slug: string;
    workspace_name: string;
    owner_email: string | null;
    framework_id: string | null;
  }[]>`
    SELECT p.id AS project_id, p.name AS project_name, p.slug AS project_slug,
           w.name AS workspace_name, u.email AS owner_email, p.framework_id
    FROM projects p
    JOIN workspaces w ON w.id = p.workspace_id
    LEFT JOIN users u ON u.id = w.owner_id
    WHERE p.id = ANY(${ids})
  `;
  const metaById = new Map(meta.map((m) => [m.project_id, m]));

  // Per-pid memory probe via /proc — bounded, never throws. Linux only.
  const enriched = await Promise.all(
    snap.map(async (s) => {
      let memoryBytes: number | null = null;
      if (process.platform === "linux" && s.pid) {
        try {
          const status = await readFile(`/proc/${s.pid}/status`, "utf-8");
          const m = /^VmRSS:\s+(\d+)\s+kB/m.exec(status);
          if (m) memoryBytes = parseInt(m[1] ?? "0", 10) * 1024;
        } catch {
          /* process gone, ignore */
        }
      }
      const m = metaById.get(s.projectId);
      return {
        ...s,
        listenAddr: `127.0.0.1:${s.port}`,
        memoryBytes,
        projectName: m?.project_name ?? "(unknown — project deleted?)",
        projectSlug: m?.project_slug ?? "—",
        workspaceName: m?.workspace_name ?? "—",
        ownerEmail: m?.owner_email ?? null,
        frameworkId: m?.framework_id ?? "—",
      };
    })
  );

  const summary = {
    total: enriched.length,
    alive: enriched.filter((r) => r.alive).length,
    ready: enriched.filter((r) => r.ready).length,
    totalMemoryBytes: enriched.reduce((s, r) => s + (r.memoryBytes ?? 0), 0),
  };

  return c.json({ data: { servers: enriched, summary } });
});

// ─── Kill a dev-server (platform admin) ───────────────────
adminOpsRoutes.delete("/dev-servers/:projectId", async (c) => {
  const projectId = c.req.param("projectId");
  const { stopDevServer } = await import("../projects/dev-server.js");
  try {
    await stopDevServer(projectId);
    return c.json({ ok: true, projectId });
  } catch (e) {
    return c.json({ ok: false, reason: e instanceof Error ? e.message : "kill failed" }, 500);
  }
});
