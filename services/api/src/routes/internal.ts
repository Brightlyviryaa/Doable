// What rigo-api cannot do itself: run the code of the services, and the
// database that an app has. Only for it, by the secret that both know.
import { createHash, timingSafeEqual } from "node:crypto";
import { Hono } from "hono";
import { stream } from "hono/streaming";
import { connectorQueries } from "@doable/db";
import { sql } from "../db/index.js";
import { INTERNAL_SECRET } from "../lib/secrets.js";
import { getIntegrationActions, runAction } from "../integrations/runner.js";
import { runOnProject } from "../data-worker/pool.js";
import type { WorkerRequest } from "../data-worker/types.js";
import { runPipeline, type PipelineInput } from "../deploy/pipeline.js";
import { getConnectorManager } from "../mcp/connector-manager.js";
import type { RunActionParams } from "../integrations/types.js";
import { internalPreviewRoutes } from "./internal-preview.js";
import { internalStateRoutes } from "./internal-state.js";
import { internalTurnRoutes } from "./internal-turn.js";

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

internalRoutes.route("/preview", internalPreviewRoutes);
internalRoutes.route("/turn", internalTurnRoutes);
internalRoutes.route("/", internalStateRoutes);

internalRoutes.post("/database", async (c) => {
  const { project, request } = await c.req.json<{ project: string; request: Omit<WorkerRequest, "id"> }>();
  return c.json(await runOnProject(project, request));
});

// Builds and publishes a project. A line for each piece of its log, and one at
// the end. What is in the database, rigo-api reads there.
internalRoutes.post("/deploy", async (c) => {
  const asked = await c.req.json<Omit<PipelineInput, "onBuildLog">>();
  return stream(c, async (lines) => {
    const say = (value: unknown) => lines.write(`${JSON.stringify(value)}\n`);
    try {
      const { status, error, errorCode } = await runPipeline({ ...asked, onBuildLog: async (log) => void (await say({ log })) });
      await say({ result: { status, error, errorCode } });
    } catch (error) {
      await say({ result: { status: "failed", error: error instanceof Error ? error.message : String(error) } });
    }
  });
});

internalRoutes.post("/tool", async (c) => {
  const asked = await c.req.json<{ connector: string; tool: string; arguments: Record<string, unknown> }>();
  const row = await connectorQueries(sql).getConnector(asked.connector);
  if (!row || row.server_command !== "builtin:data") return c.json({ error: "Connector not found" }, 404);
  const result = await getConnectorManager().callTool(
    {
      id: row.id,
      workspaceId: row.workspace_id,
      projectId: row.project_id ?? undefined,
      scope: row.scope,
      name: row.name,
      transportType: "stdio",
      serverCommand: "builtin:data",
      authType: "none",
      status: "active",
      createdBy: row.created_by,
      createdAt: new Date(row.created_at),
      updatedAt: new Date(row.updated_at),
    },
    asked.tool,
    asked.arguments,
  );
  return c.json(result);
});
