import type postgres from "postgres";
import type {
  WorkspaceRow,
  WorkspaceMemberRow,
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

    async listByUser(userId: string): Promise<WorkspaceRow[]> {
      return sql<WorkspaceRow[]>`
        SELECT w.* FROM workspaces w
        INNER JOIN workspace_members wm ON wm.workspace_id = w.id
        WHERE wm.user_id = ${userId}
        ORDER BY w.updated_at DESC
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
  };
}
