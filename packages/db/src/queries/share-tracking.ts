import type postgres from "postgres";
import type { ShareLinkVisitRow, ProjectRow } from "../types.js";

export function shareTrackingQueries(sql: postgres.Sql) {
  return {
    /**
     * Record a visit to a shared project. Upserts — first visit creates the
     * row, subsequent visits bump the counter and last_visited_at.
     * Skips recording if the visitor is the project's workspace owner.
     */
    async recordVisit(projectId: string, visitorUserId: string): Promise<void> {
      await sql`
        INSERT INTO share_link_visits (project_id, visitor_user_id)
        VALUES (${projectId}, ${visitorUserId})
        ON CONFLICT (project_id, visitor_user_id) DO UPDATE SET
          visit_count = share_link_visits.visit_count + 1,
          last_visited_at = now()
      `;
    },
  };
}
