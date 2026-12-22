import type postgres from "postgres";
import type {
  WorkspaceRow,
  WorkspaceMemberRow,
  WorkspaceInviteRow,
} from "../types.js";
import type { WorkspacePlan, WorkspaceRole } from "@doable/shared";
import { PLAN_LIMITS, WORKSPACE_PLANS } from "@doable/shared";
import crypto from "node:crypto";

export function workspaceQueries(sql: postgres.Sql) {
  return {
    async findById(id: string): Promise<WorkspaceRow | undefined> {
      const [workspace] = await sql<WorkspaceRow[]>`
        SELECT * FROM workspaces WHERE id = ${id}
      `;
      return workspace;
    },

    async findBySlug(slug: string): Promise<WorkspaceRow | undefined> {
      const [workspace] = await sql<WorkspaceRow[]>`
        SELECT * FROM workspaces WHERE slug = ${slug}
      `;
      return workspace;
    },

    async listByUser(userId: string): Promise<WorkspaceRow[]> {
      return sql<WorkspaceRow[]>`
        SELECT w.* FROM workspaces w
        INNER JOIN workspace_members wm ON wm.workspace_id = w.id
        WHERE wm.user_id = ${userId}
        ORDER BY w.updated_at DESC
      `;
    },

    /**
     * Highest plan among the workspaces this user OWNS, ranked by the
     * WORKSPACE_PLANS order (free < pro < business < enterprise). Used so a
     * newly created workspace inherits the creator's plan instead of being born
     * on 'free' (which imposes the 3-project + low-credit caps). Returns 'free'
     * when the user owns no workspaces yet. On self-hosted, the owner's primary
     * workspace is 'enterprise' (firstUserBootstrap), so this returns
     * 'enterprise' and new workspaces inherit it.
     */
    async highestOwnedPlan(userId: string): Promise<WorkspacePlan> {
      const rows = await sql<{ plan: WorkspacePlan }[]>`
        SELECT plan FROM workspaces WHERE owner_id = ${userId}
      `;
      let best: WorkspacePlan = "free";
      for (const { plan } of rows) {
        if (WORKSPACE_PLANS.indexOf(plan) > WORKSPACE_PLANS.indexOf(best)) {
          best = plan;
        }
      }
      return best;
    },

    async create(
      data: {
        name: string;
        slug: string;
        description?: string;
        ownerId: string;
        plan?: WorkspacePlan;
      },
      tx?: postgres.Sql
    ): Promise<WorkspaceRow> {
      const plan = data.plan ?? "free";
      const limits = PLAN_LIMITS[plan];

      // Postgres integer columns cap at int32; the 'enterprise' plan's
      // dailyCredits/monthlyCredits are Infinity. Insert MAX_INT instead, exactly
      // as creditQueries does (queries/credits.ts) — otherwise the credit_balances
      // INSERT below throws 22P02 (invalid integer input) and the whole workspace
      // create 500s. This path was previously only exercised with plan='free'
      // (existing enterprise workspaces were created free then promoted), so the
      // Infinity case was latent until workspaces inherit 'enterprise' on create.
      const MAX_INT = 2147483647;
      const dailyCredits = Number.isFinite(limits.dailyCredits) ? limits.dailyCredits : MAX_INT;
      const monthlyCredits = Number.isFinite(limits.monthlyCredits) ? limits.monthlyCredits : MAX_INT;

      // The four inserts below MUST be atomic. If the workspace_members
      // insert fails (as happened when the 071 RLS WITH CHECK was recursive
      // — see migration 074), the caller would otherwise be left with an
      // orphan workspace row and a user who can't see it. Wrap in a
      // transaction whenever we don't already have one.
      const run = async (q: postgres.Sql): Promise<WorkspaceRow> => {
        const [workspace] = await q<WorkspaceRow[]>`
          INSERT INTO workspaces (name, slug, description, owner_id, plan)
          VALUES (${data.name}, ${data.slug}, ${data.description ?? null}, ${data.ownerId}, ${plan})
          RETURNING *
        `;

        await q`
          INSERT INTO workspace_members (workspace_id, user_id, role)
          VALUES (${workspace!.id}, ${data.ownerId}, 'owner')
        `;

        await q`
          INSERT INTO credit_balances (user_id, workspace_id, daily_credits, monthly_credits, rollover_credits, plan_type, daily_reset_at, monthly_reset_at)
          VALUES (
            ${data.ownerId}, ${workspace!.id},
            ${dailyCredits}, ${monthlyCredits}, 0, ${plan},
            now() + interval '1 day', now() + interval '1 month'
          )
          ON CONFLICT (user_id, workspace_id) DO NOTHING
        `;

        await q`
          INSERT INTO workspace_ai_settings (workspace_id, show_model_selector)
          VALUES (${workspace!.id}, false)
          ON CONFLICT (workspace_id) DO NOTHING
        `;

        return workspace!;
      };

      if (tx) return run(tx);
      return sql.begin((newTx) => run(newTx as unknown as postgres.Sql)) as Promise<WorkspaceRow>;
    },

    // ─── Members ──────────────────────────────────────────────
    async listMembers(workspaceId: string): Promise<WorkspaceMemberRow[]> {
      return sql<WorkspaceMemberRow[]>`
        SELECT * FROM workspace_members
        WHERE workspace_id = ${workspaceId}
        ORDER BY joined_at ASC
      `;
    },

    async getMemberRole(
      workspaceId: string,
      userId: string
    ): Promise<WorkspaceRole | null> {
      const [member] = await sql<WorkspaceMemberRow[]>`
        SELECT * FROM workspace_members
        WHERE workspace_id = ${workspaceId} AND user_id = ${userId}
      `;
      return member?.role ?? null;
    },

    async getUserWorkspaces(
      userId: string
    ): Promise<(WorkspaceRow & { role: WorkspaceRole })[]> {
      return sql<(WorkspaceRow & { role: WorkspaceRole })[]>`
        SELECT w.*, wm.role
        FROM workspaces w
        INNER JOIN workspace_members wm ON wm.workspace_id = w.id
        WHERE wm.user_id = ${userId}
        ORDER BY w.updated_at DESC
      `;
    },

    // ─── Invites ──────────────────────────────────────────────
    async createInvite(
      workspaceId: string,
      email: string,
      role: string,
      invitedBy: string,
      expiresInDays: number = 7
    ): Promise<WorkspaceInviteRow> {
      const token = crypto.randomBytes(32).toString("hex");
      const expiresAt = new Date();
      expiresAt.setDate(expiresAt.getDate() + expiresInDays);

      const [invite] = await sql<WorkspaceInviteRow[]>`
        INSERT INTO workspace_invites (workspace_id, email, role, token, invited_by, expires_at)
        VALUES (${workspaceId}, ${email.toLowerCase()}, ${role}, ${token}, ${invitedBy}, ${expiresAt})
        RETURNING *
      `;
      return invite!;
    },
  };
}
