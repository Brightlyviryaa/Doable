// What rigo-api cannot do itself: run the code of the services, and the
// database that an app has. Only for it, by the secret that both know.
import { createHash, timingSafeEqual } from "node:crypto";
import { Hono } from "hono";
import { INTERNAL_SECRET } from "../lib/secrets.js";
import { getIntegrationActions, runAction } from "../integrations/runner.js";
import { runOnProject } from "../data-worker/pool.js";
import type { WorkerRequest } from "../data-worker/types.js";
import type { RunActionParams } from "../integrations/types.js";
import { internalStateRoutes } from "./internal-state.js";

export const internalRoutes = new Hono({ strict: false });

const digest = (text: string) => createHash("sha256").update(text).digest();

internalRoutes.use("*", async (c, next) => {
  const given = c.req.header("x-internal-secret") ?? "";
  if (!timingSafeEqual(digest(given), digest(INTERNAL_SECRET))) return c.json({ error: "Forbidden" }, 403);
  return next();
});

internalRoutes.onError((error, c) => c.json({ error: error.message }, 500));

internalRoutes.post("/action", async (c) => c.json(await runAction(await c.req.json<RunActionParams>())));

internalRoutes.post("/actions", async (c) => {
  const { integration, full } = await c.req.json<{ integration: string; full?: boolean }>();
  const actions = await getIntegrationActions(integration);
  if (full) return c.json(actions);
  return c.json(
    actions.map(({ name, displayName, description }) => ({
      name,
      displayName: displayName ?? name,
      description: description ?? "",
    })),
  );
});

internalRoutes.route("/", internalStateRoutes);

internalRoutes.post("/database", async (c) => {
  const { project, request } = await c.req.json<{ project: string; request: Omit<WorkerRequest, "id"> }>();
  return c.json(await runOnProject(project, request));
});
