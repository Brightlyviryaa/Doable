import type postgres from "postgres";

export interface ModeToolConfig {
  mode: string;
  allowed_tools: string[];
  description: string | null;
  updated_by: string | null;
  updated_at: Date;
}

export function modeToolQueries(sql: postgres.Sql) {
  return {
    async list(): Promise<ModeToolConfig[]> {
      return sql<ModeToolConfig[]>`
        SELECT mode, allowed_tools, description, updated_by, updated_at
        FROM mode_tool_config
        ORDER BY mode ASC
      `;
    },
  };
}
