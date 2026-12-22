// The servers of previews, and the browser that takes pictures of them. rigo-api
// says who may do what.
import { Hono } from "hono";
import { relayEvents } from "../build-events/relay.js";
import { ensureDependencies, isProjectScaffolded } from "../projects/file-manager.js";
import { getDevServersSnapshot } from "../projects/dev-server-core.js";
import {
  getDevServerInternalUrl,
  getDevServerUrl,
  isRunning,
  startDevServer,
  stopDevServer,
} from "../projects/dev-server.js";
import { captureProjectThumbnail, probePreviewRuntime } from "../thumbnails/capture.js";

interface Asked {
  do: string;
  project: string;
  user?: string;
  url?: string;
  retries?: number;
  retryDelayMs?: number;
  triggeredBy?: "admin" | "regenerate" | "auto";
  after?: number | null;
}

export const internalPreviewRoutes = new Hono({ strict: false });

internalPreviewRoutes.post("/", async (c) => {
  const asked = await c.req.json<Asked>();
  const { project } = asked;
  switch (asked.do) {
    case "list":
      return c.json(getDevServersSnapshot());
    case "find": {
      const url = getDevServerInternalUrl(project);
      return c.json({ port: url ? Number(new URL(url).port) : null });
    }
    case "events":
      return relayEvents(project, asked.after ?? null);
    case "start":
      if (isRunning(project)) {
        const url = getDevServerInternalUrl(project);
        return c.json({ url: getDevServerUrl(project), port: url ? Number(new URL(url).port) : null });
      }
      if (!isProjectScaffolded(project)) return c.json({ url: null });
      await ensureDependencies(project);
      return c.json(await startDevServer(project, { userId: asked.user }));
    case "restart":
      await stopDevServer(project);
      if (!isProjectScaffolded(project)) return c.json({ url: null });
      return c.json(await startDevServer(project, { userId: asked.user }));
    case "stop":
      await stopDevServer(project);
      return c.json({});
    case "picture": {
      const url = asked.url ?? `http://127.0.0.1:${process.env.API_PORT ?? "4000"}/preview/${project}/`;
      const { retries, retryDelayMs, triggeredBy } = asked;
      return c.json({ taken: (await captureProjectThumbnail(project, url, { retries, retryDelayMs, triggeredBy })) !== null });
    }
    case "probe":
      return c.json((asked.url ? await probePreviewRuntime(asked.url).catch(() => null) : null) ?? {});
    default:
      return c.json({ error: "Unknown request" }, 400);
  }
});
