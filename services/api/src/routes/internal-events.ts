// What a build says, for those who follow the project.
import { Hono } from "hono";
import { relayEvents } from "../build-events/relay.js";

export const internalEventsRoutes = new Hono({ strict: false });

internalEventsRoutes.post("/", async (c) => {
  const asked = await c.req.json<{ project: string; after?: number | null }>();
  return relayEvents(asked.project, asked.after ?? null);
});
