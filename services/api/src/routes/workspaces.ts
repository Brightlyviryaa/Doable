import { Hono, type Context } from "hono";
import { z } from "zod";
import { sql } from "../db/index.js";
import { workspaceQueries, userQueries, environmentQueries } from "@doable/db";
import { type AuthEnv } from "../middleware/auth.js";
import { authMiddlewareWithRls } from "../middleware/rls.js";
import { requireRole } from "../middleware/workspace-role.js";
import { SLUG_REGEX, SLUG_MIN_LENGTH, SLUG_MAX_LENGTH, type WorkspacePlan } from "@doable/shared";
import { getEffectivePlanLimits } from "../services/plan-limits.js";
import { sendTemplatedEmail } from "../lib/email.js";
import { ensureBuiltinConnectorsForWorkspace } from "../mcp/builtin-connectors.js";
import { applyPlatformAiDefault } from "./auth/platform-ai-bootstrap.js";

const workspaces = workspaceQueries(sql);
const users = userQueries(sql);
const envs = environmentQueries(sql);

// The other routes of workspaces are in crates/rigo-api.
export const workspaceRoutes = new Hono<AuthEnv>({ strict: false });

// Auth + per-request RLS context. Sets `doable.current_user_id` for the
// duration of each request so migrations 045/071/076 enforce row-level
// visibility on workspace_members, projects, users, etc.
workspaceRoutes.use("*", authMiddlewareWithRls);

// ─── Create Workspace ───────────────────────────────────────
/** Strip HTML/script tags from user-supplied names to prevent stored XSS */
const safeName = (s: string) => s.replace(/<[^>]*>/g, "").trim();

const createSchema = z.object({
  name: z.string().min(1).max(100).transform(safeName).pipe(z.string().min(1, "Name cannot be empty after sanitization")),
  slug: z.string().min(SLUG_MIN_LENGTH).max(SLUG_MAX_LENGTH).regex(SLUG_REGEX),
  description: z.string().max(500).optional(),
  environmentId: z.string().uuid().optional(),
});

workspaceRoutes.post("/", async (c) => {
  const userId = c.get("userId");
  const body = await c.req.json();
  const parsed = createSchema.safeParse(body);

  if (!parsed.success) {
    return c.json(
      { error: "Validation failed", details: parsed.error.flatten().fieldErrors },
      400
    );
  }

  const existing = await workspaces.findBySlug(parsed.data.slug);
  if (existing) {
    return c.json({ error: "A workspace with this slug already exists" }, 409);
  }

  // Inherit the creator's plan so an Enterprise/Pro owner's new workspaces are
  // not born on 'free' — which would impose the 3-project + low-credit caps and
  // surface as the reported "new workspace is Free / 4 of 3 projects, none
  // visible" bug. We use the highest plan among the user's existing OWNED
  // workspaces (falling back to 'free' if they own none). On self-hosted, the
  // owner's primary workspace is 'enterprise' (firstUserBootstrap promotes it),
  // so new workspaces correctly inherit 'enterprise'. firstUserBootstrap only
  // promoted the user's *then-existing* workspaces, never ones created later —
  // this closes that gap at the source for every install method.
  const inheritedPlan = await workspaces.highestOwnedPlan(userId);

  let workspace;
  try {
    workspace = await workspaces.create({
      name: parsed.data.name,
      slug: parsed.data.slug,
      description: parsed.data.description,
      ownerId: userId,
      plan: inheritedPlan,
    });
  } catch (err) {
    // BUG-R13-WORKSPACE-SLUG-500: the line-100 pre-check races with
    // concurrent inserts (qa-admin + qa-member POSTing the same slug at
    // once, or any two requests landing between the SELECT and INSERT).
    // Postgres surfaces the unique-violation on `workspaces_slug_key` as
    // code 23505; map it to the same friendly 409 the pre-check returns
    // instead of bubbling the raw constraint name to the client (which
    // would otherwise leak `workspaces_slug_key` via the global onError
    // handler in dev mode and trip schema-enumeration scanners).
    if ((err as { code?: string } | null)?.code === "23505") {
      return c.json({ error: "A workspace with this slug already exists" }, 409);
    }
    throw err;
  }

  // Provision built-in MCP Apps (e.g., Presentation Builder).
  await ensureBuiltinConnectorsForWorkspace(workspace.id, userId);

  // Apply platform AI defaults so AI/app-generation works out of the box in
  // EVERY new workspace — not just the auto-created signup workspace (which is
  // the only place this used to run, leaving additionally-created workspaces
  // on the dead "Copilot / Server Default" with no provider → "the AI didn't
  // edit any files"). Clones/provisions the platform-configured provider and
  // sets the workspace default. Non-fatal: workspace creation still succeeds
  // if AI isn't configured on this install.
  try {
    await applyPlatformAiDefault(workspace.id, userId, inheritedPlan);
  } catch (err) {
    console.warn(`[workspaces] Failed to apply platform AI defaults to ${workspace.id}:`, err);
  }

  // If an environment was selected, clone it into the new workspace and apply
  if (parsed.data.environmentId) {
    try {
      const cloned = await envs.clone(parsed.data.environmentId, workspace.id, userId);
      await envs.applyToWorkspace(workspace.id, cloned.id);
    } catch {
      // Non-fatal: workspace created but environment clone failed
      console.warn(`Failed to clone environment ${parsed.data.environmentId} into workspace ${workspace.id}`);
    }
  }

  return c.json({ data: workspace }, 201);
});

// ─── Invite Member (by email) ──────────────────────────────
const inviteSchema = z.object({
  email: z.string().email(),
  role: z.enum(["admin", "member", "viewer"]),
});

// Shared handler for both POST mounts. Two paths exist for historical
// reasons: `/members/invite` is the original, `/invites` is the canonical
// REST shape documented in TC-WS-INVITES.md (BUG-CORPUS-WS-002 — POST
// `/invites` previously 404'd because only the GET was mounted under that
// path). Both POST handlers share this function so behaviour stays
// identical.
async function inviteMemberHandler(c: Context<AuthEnv>) {
  const workspaceId = c.req.param("id");
  if (!workspaceId) return c.json({ error: "Workspace ID required" }, 400);
  const userId = c.get("userId");
  let body: unknown;
  try {
    body = await c.req.json();
  } catch {
    return c.json({ error: "Invalid JSON body" }, 400);
  }
  const parsed = inviteSchema.safeParse(body);

  if (!parsed.success) {
    return c.json(
      { error: "Validation failed", details: parsed.error.flatten().fieldErrors },
      400
    );
  }

  // Check if user is already a member.
  // BUG-CORPUS-PROJ-005 (same root cause): under authMiddlewareWithRls the
  // users_workspace_visible RLS policy hides users who don't share a
  // workspace with the caller — exactly the cohort being invited. Use
  // the SECURITY DEFINER lookup so the "user already a member" 409 short-
  // circuit doesn't silently miss known users on RLS-gated routes.
  const existingUser = await users.findByEmailForInvite(parsed.data.email);
  if (existingUser) {
    const existingRole = await workspaces.getMemberRole(workspaceId, existingUser.id);
    if (existingRole) {
      return c.json({ error: "User is already a member of this workspace" }, 409);
    }
  }

  // Enforce plan member limit
  const workspace = await workspaces.findById(workspaceId);
  if (workspace) {
    const effectiveLimits = await getEffectivePlanLimits();
    const limits = effectiveLimits[workspace.plan as WorkspacePlan] ?? effectiveLimits.free;
    const members = await workspaces.listMembers(workspaceId);
    if (members.length >= limits.maxMembers) {
      return c.json({
        error: `Member limit reached (${limits.maxMembers} for ${workspace.plan} plan). Upgrade to invite more.`,
      }, 403);
    }
  }

  // Create invite
  const invite = await workspaces.createInvite(
    workspaceId,
    parsed.data.email,
    parsed.data.role,
    userId
  );

  // Send invite email (queued, non-blocking)
  const appUrl = process.env.NEXT_PUBLIC_APP_URL ?? "http://localhost:3000";
  const acceptUrl = `${appUrl}/invite/${invite.token}`;
  const inviterUser = await users.findById(userId);
  sendTemplatedEmail(parsed.data.email, "invite", {
    workspaceName: workspace?.name ?? "a workspace",
    inviterName: inviterUser?.display_name ?? inviterUser?.email ?? "Someone",
    acceptUrl,
  }).catch((err) => {
    console.error(`[Invite] Failed to send invite email to ${parsed.data.email}:`, err instanceof Error ? err.message : err);
  }); // fire-and-forget but log failures

  return c.json({ data: invite }, 201);
}

workspaceRoutes.post("/:id/members/invite", requireRole("admin"), inviteMemberHandler);
workspaceRoutes.post("/:id/invites", requireRole("admin"), inviteMemberHandler);
