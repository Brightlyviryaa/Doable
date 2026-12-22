import type postgres from "postgres";

export interface PlatformAiDefaultRow {
  plan: string;
  source: string;
  copilot_account_id: string | null;
  copilot_model: string | null;
  provider_id: string | null;
  provider_model: string | null;
  updated_by: string | null;
  created_at: string;
  updated_at: string;
}

export function platformAiDefaultsQueries(sql: postgres.Sql) {
  return {
    /** Get the platform AI default for a specific plan tier. */
    async getForPlan(plan: string): Promise<PlatformAiDefaultRow | null> {
      const [row] = await sql<PlatformAiDefaultRow[]>`
        SELECT * FROM platform_ai_defaults WHERE plan = ${plan}
      `;
      return row ?? null;
    },
  };
}
