import type postgres from "postgres";
import type { DeploymentRow } from "../types.js";

export function deploymentQueries(sql: postgres.Sql) {
  return {
    async updateStatus(
      id: string,
      status: string,
      extra?: {
        url?: string;
        buildLog?: string;
        errorMessage?: string;
        buildTimeMs?: number;
        deployTimeMs?: number;
      }
    ): Promise<DeploymentRow | undefined> {
      const now = new Date();
      const startedAt = status === "building" ? now : undefined;
      const completedAt =
        status === "live" || status === "failed" ? now : undefined;

      const [row] = await sql<DeploymentRow[]>`
        UPDATE deployments
        SET status = ${status},
            url = COALESCE(${extra?.url ?? null}, url),
            build_log = COALESCE(${extra?.buildLog ?? null}, build_log),
            error_message = COALESCE(${extra?.errorMessage ?? null}, error_message),
            build_time_ms = COALESCE(${extra?.buildTimeMs ?? null}, build_time_ms),
            deploy_time_ms = COALESCE(${extra?.deployTimeMs ?? null}, deploy_time_ms),
            started_at = COALESCE(${startedAt ?? null}, started_at),
            completed_at = COALESCE(${completedAt ?? null}, completed_at)
        WHERE id = ${id}
        RETURNING *
      `;
      return row;
    },

    // ─── Artifact Tracking ──────────────────────────────────

    async createArtifacts(
      deploymentId: string,
      files: Array<{ path: string; size: number; hash: string }>
    ): Promise<void> {
      if (files.length === 0) return;

      // Batch insert artifacts
      await sql`
        INSERT INTO deployment_artifacts ${sql(
          files.map((f) => ({
            deployment_id: deploymentId,
            file_path: f.path,
            file_size: f.size,
            content_hash: f.hash,
          }))
        )}
      `;
    },
  };
}
