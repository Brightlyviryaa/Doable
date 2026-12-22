/**
 * Workspace sandbox HTTP endpoints — consumed by the doable-CLI per
 * SandboxAgnosticSandboxingPRD ch 10.
 *
 *   GET    /workspaces/:wsId/sandbox/profiles/:key      — resolved profile preview
 *   GET    /workspaces/:wsId/sandbox/backends           — registry probe (admin)
 *
 * The settings, rules and audit are served by crates/rigo-api.
 */

import { Hono } from "hono";
import { sql } from "../../db/index.js";
import { authMiddleware, type AuthEnv } from "../../middleware/auth.js";
import { resolveProfile } from "../../sandbox/profile-resolver.js";
import { getSandboxRegistry } from "../../../../../packages/dovault/src/sandbox-registry.js";

export const workspaceSandboxRoutes = new Hono<AuthEnv>({ strict: false });

workspaceSandboxRoutes.use("*", authMiddleware);

// GET /workspaces/:wsId/sandbox/profiles/:key — resolved profile
workspaceSandboxRoutes.get("/:wsId/sandbox/profiles/:key", async (c) => {
  const wsId = c.req.param("wsId");
  const key = c.req.param("key");
  const userId = c.get("userId");
  const [member] = await sql`SELECT role FROM workspace_members WHERE workspace_id = ${wsId} AND user_id = ${userId}`;
  if (!member) return c.json({ error: "Not a member" }, 403);

  const profile = await resolveProfile(key as any, {
    projectId: "_preview",
    workspaceId: wsId,
    userId,
    sessionId: "_preview",
    hardening: (process.env.DOABLE_HARDENING_LEVEL as any) ?? "dev",
  }).catch((e) => ({ error: e instanceof Error ? e.message : String(e) }));
  return c.json({ profile });
});

// GET /workspaces/:wsId/sandbox/backends — registry probe (admin diagnostics)
workspaceSandboxRoutes.get("/:wsId/sandbox/backends", async (c) => {
  const wsId = c.req.param("wsId");
  const userId = c.get("userId");
  const [member] = await sql`SELECT role FROM workspace_members WHERE workspace_id = ${wsId} AND user_id = ${userId}`;
  if (!member || (member.role !== "owner" && member.role !== "admin")) {
    return c.json({ error: "Forbidden" }, 403);
  }
  const probes = await getSandboxRegistry().probeAll();
  return c.json({ backends: probes });
});
