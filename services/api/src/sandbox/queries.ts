/**
 * Sandbox rule queries.
 *
 * Lightweight wrapper around the `workspace_sandbox_settings` and
 * `workspace_sandbox_rules` tables (Migration 073). Lives in the API
 * service rather than `@doable/db` because it's tightly coupled to the
 * sandbox enforcement layer next door (rule-matcher.ts).
 */

import { sql } from "../db/index.js";
import type { SandboxRule, SandboxRuleAction } from "./rule-matcher.js";

/**
 * Fetch settings for a workspace; returns the row-with-defaults shape
 * even when no row has been inserted yet (saves the caller from
 * special-casing the empty state in every consumer).
 */
export async function getSandboxSettings(
  workspaceId: string,
): Promise<{ tool_default_action: SandboxRuleAction; network_default_action: SandboxRuleAction }> {
  const [row] = await sql<{
    tool_default_action: SandboxRuleAction;
    network_default_action: SandboxRuleAction;
  }[]>`
    SELECT tool_default_action, network_default_action
    FROM workspace_sandbox_settings
    WHERE workspace_id = ${workspaceId}
  `;
  return row ?? { tool_default_action: "allow", network_default_action: "allow" };
}

export async function listSandboxRules(workspaceId: string): Promise<SandboxRule[]> {
  return sql<SandboxRule[]>`
    SELECT id, workspace_id, rule_type, pattern, action, priority, description
    FROM workspace_sandbox_rules
    WHERE workspace_id = ${workspaceId}
    ORDER BY rule_type, priority ASC, created_at ASC
  `;
}
