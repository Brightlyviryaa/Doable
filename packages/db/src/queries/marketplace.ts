import type postgres from "postgres";
import { environmentQueries } from "./environments.js";
import type { EnvironmentWithItems } from "./environments-types.js";

export function marketplaceQueries(sql: postgres.Sql) {
  const environments = environmentQueries(sql);
  return {
    /**
     * The environment a project works with: its own, that of its workspace, or
     * none, which means everything in the workspace.
     */
    async resolveEffectiveEnvironment(
      workspaceId: string,
      projectId?: string,
    ): Promise<{ environment: EnvironmentWithItems | null; source: "project" | "workspace" | "default" }> {
      if (projectId) {
        const [own] = await sql<{ environment_id: string }[]>`
          SELECT environment_id FROM project_environments WHERE project_id = ${projectId}
        `;
        const environment = own && (await environments.getById(own.environment_id));
        if (environment) return { environment, source: "project" };
      }
      const chosen = await environments.getDefault(workspaceId);
      const environment = chosen && (await environments.getById(chosen.id));
      if (environment) return { environment, source: "workspace" };
      return { environment: null, source: "default" };
    },
  };
}
