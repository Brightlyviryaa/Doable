import { Hono } from "hono";
import type { AuthEnv } from "../../middleware/auth.js";
import {
  isProjectScaffolded,
  ensureDependencies,
} from "../../projects/file-manager.js";
import {
  startDevServer,
  stopDevServer,
  getDevServerUrl,
  isRunning,
} from "../../projects/dev-server.js";

export const devServerFileRoutes = new Hono<AuthEnv>({ strict: false });

// ─── GET /projects/:id/preview-url ─ Get dev server URL ─────

devServerFileRoutes.get("/projects/:id/preview-url", async (c) => {
  const projectId = c.req.param("id");

  // If server is running, return its URL
  if (isRunning(projectId)) {
    const url = getDevServerUrl(projectId);
    return c.json({ data: { url, running: true } });
  }

  // If project is scaffolded, ensure deps installed and auto-start the dev server
  if (isProjectScaffolded(projectId)) {
    try {
      const uid = c.get("userId");
      await ensureDependencies(projectId);
      const { url } = await startDevServer(projectId, uid ? { userId: uid } : undefined);
      return c.json({ data: { url, running: true } });
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      return c.json(
        { error: `Failed to start dev server: ${msg}`, data: { url: null, running: false } },
        500,
      );
    }
  }

  return c.json({ data: { url: null, running: false } });
});

// ─── POST /projects/:id/dev-server/stop ─ Stop dev server ───

devServerFileRoutes.post("/projects/:id/dev-server/stop", async (c) => {
  const projectId = c.req.param("id");

  await stopDevServer(projectId);
  return c.json({ data: { stopped: true } });
});

// ─── POST /projects/:id/dev-server/restart ─ Restart server ─

devServerFileRoutes.post("/projects/:id/dev-server/restart", async (c) => {
  const projectId = c.req.param("id");

  // Stop if running
  await stopDevServer(projectId);

  // Start fresh with a timeout to prevent hanging HTTP requests
  if (isProjectScaffolded(projectId)) {
    try {
      const uid = c.get("userId");
      const startPromise = startDevServer(projectId, uid ? { userId: uid } : undefined);
      const timeoutPromise = new Promise<never>((_, reject) =>
        setTimeout(() => reject(new Error("Dev server start timed out (60s)")), 60_000)
      );
      const { url, port } = await Promise.race([startPromise, timeoutPromise]);
      return c.json({ data: { url, port, running: true } });
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      return c.json({ error: `Failed to restart dev server: ${msg}` }, 500);
    }
  }

  return c.json({ error: "Project not scaffolded" }, 400);
});
