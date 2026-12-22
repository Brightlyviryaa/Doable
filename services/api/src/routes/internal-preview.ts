// The browser that takes pictures of previews, and what a build says.
import { Hono } from "hono";
import { relayEvents } from "../build-events/relay.js";
import { captureProjectThumbnail, probePreviewRuntime } from "../thumbnails/capture.js";

interface Asked {
  do: string;
  project: string;
  url: string;
  retries?: number;
  retryDelayMs?: number;
  triggeredBy?: "admin" | "regenerate" | "auto";
  after?: number | null;
}

export const internalPreviewRoutes = new Hono({ strict: false });

internalPreviewRoutes.post("/", async (c) => {
  const asked = await c.req.json<Asked>();
  const { project, url, retries, retryDelayMs, triggeredBy } = asked;
  switch (asked.do) {
    case "events":
      return relayEvents(project, asked.after ?? null);
    case "picture":
      return c.json({ taken: (await captureProjectThumbnail(project, url, { retries, retryDelayMs, triggeredBy })) !== null });
    case "probe":
      return c.json((await probePreviewRuntime(url).catch(() => null)) ?? {});
    default:
      return c.json({ error: "Unknown request" }, 400);
  }
});
