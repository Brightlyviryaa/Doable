import type postgres from "postgres";

// ─── Row Types ────────────────────────────────────────────

export interface ContextSkillRow {
  id: string;
  scope: "workspace" | "project" | "user";
  workspace_id: string;
  project_id: string | null;
  user_id: string | null;
  skill_name: string;
  description: string;
  skill_content: string;
  auto_invoke: boolean;
  created_at: Date;
  updated_at: Date;
}

/** Companion file row (multi-file skill folder support). SKILL.md lives in context_skills.skill_content. */
export interface ContextSkillFileRow {
  id: string;
  skill_id: string;
  file_path: string;
  content: string;
  created_at: Date;
  updated_at: Date;
}

/** Skill row + its companion files, used for materialization. */
export interface SkillWithFiles extends ContextSkillRow {
  files: ContextSkillFileRow[];
}

export interface ContextRuleRow {
  id: string;
  scope: "workspace" | "project" | "user";
  workspace_id: string;
  project_id: string | null;
  user_id: string | null;
  rule_name: string;
  file_patterns: string[];
  content: string;
  created_at: Date;
  updated_at: Date;
}

// ─── Queries ──────────────────────────────────────────────

export function skillsQueries(sql: postgres.Sql) {
  return {
    async createSkill(params: {
      workspaceId: string;
      scope: string;
      skillName: string;
      description: string;
      skillContent: string;
      autoInvoke?: boolean;
      projectId?: string;
      userId?: string;
    }) {
      const [row] = await sql<ContextSkillRow[]>`
        INSERT INTO context_skills (workspace_id, scope, skill_name, description, skill_content, auto_invoke, project_id, user_id)
        VALUES (${params.workspaceId}, ${params.scope}, ${params.skillName}, ${params.description}, ${params.skillContent}, ${params.autoInvoke ?? true}, ${params.projectId ?? null}, ${params.userId ?? null})
        RETURNING *
      `;
      return row!;
    },

    async createRule(params: {
      workspaceId: string;
      scope: string;
      ruleName: string;
      content: string;
      filePatterns: string[];
      projectId?: string;
      userId?: string;
    }) {
      const [row] = await sql<ContextRuleRow[]>`
        INSERT INTO context_rules (workspace_id, scope, rule_name, content, file_patterns, project_id, user_id)
        VALUES (${params.workspaceId}, ${params.scope}, ${params.ruleName}, ${params.content}, ${params.filePatterns}, ${params.projectId ?? null}, ${params.userId ?? null})
        RETURNING *
      `;
      return row!;
    },

    async listProjectScopedRules(workspaceId: string, projectId: string) {
      return sql<ContextRuleRow[]>`
        SELECT * FROM context_rules
        WHERE workspace_id = ${workspaceId}
          AND scope = 'project' AND project_id = ${projectId}
        ORDER BY rule_name
      `;
    },

    /**
     * Load every visible skill (and its companion files) for a session
     * scope tuple. Used by the materializer to write skill folders to disk
     * before passing skillDirectories to the Copilot SDK.
     *
     * Visibility rules:
     *   - workspace-scoped skills: always visible to any member
     *   - project-scoped skills: only when matching projectId
     *   - user-scoped skills: only when matching userId
     */
    async listSkillsForSession(
      workspaceId: string,
      projectId: string | null,
      userId: string | null,
    ): Promise<SkillWithFiles[]> {
      const skills = await sql<ContextSkillRow[]>`
        SELECT * FROM context_skills
        WHERE workspace_id = ${workspaceId}
          AND (
            scope = 'workspace'
            OR (scope = 'project' AND project_id = ${projectId})
            OR (scope = 'user' AND user_id = ${userId})
          )
        ORDER BY scope, skill_name
      `;
      if (skills.length === 0) return [];

      const ids = skills.map((s) => s.id);
      const files = await sql<ContextSkillFileRow[]>`
        SELECT * FROM context_skill_files
        WHERE skill_id = ANY(${ids})
        ORDER BY file_path
      `;
      const filesBySkill = new Map<string, ContextSkillFileRow[]>();
      for (const f of files) {
        const arr = filesBySkill.get(f.skill_id) ?? [];
        arr.push(f);
        filesBySkill.set(f.skill_id, arr);
      }
      return skills.map((s) => ({ ...s, files: filesBySkill.get(s.id) ?? [] }));
    },
  };
}
