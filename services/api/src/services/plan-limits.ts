import { sql } from "../db/index.js";
import { PLAN_LIMITS, type PlanLimits, type WorkspacePlan } from "@doable/shared";

// The limits are changed through crates/rigo-api.

const PLANS = ["free", "pro", "business", "enterprise"] as const;

let planLimitsCache: Record<string, PlanLimits> | null = null;
let planLimitsCacheTime = 0;
const CACHE_TTL = 60_000; // 1 minute

/**
 * Get effective plan limits (DB overrides merged with hardcoded defaults).
 * Cached for 1 minute. Used by other route handlers.
 */
export async function getEffectivePlanLimits(): Promise<Record<WorkspacePlan, PlanLimits>> {
  if (planLimitsCache && Date.now() - planLimitsCacheTime < CACHE_TTL) {
    return planLimitsCache as Record<WorkspacePlan, PlanLimits>;
  }

  try {
    const rows = await sql<{
      plan: string;
      max_projects: number | null;
      max_members: number | null;
      daily_credits: number | null;
      monthly_credits: number | null;
      max_file_size: number | null;
      custom_domains: boolean | null;
      analytics: boolean | null;
      priority_support: boolean | null;
    }[]>`SELECT * FROM platform_plan_limits`;

    const result: Record<string, PlanLimits> = {};
    for (const plan of PLANS) {
      const row = rows.find((r) => r.plan === plan);
      const defaults = PLAN_LIMITS[plan];
      result[plan] = {
        maxProjects: row?.max_projects ?? defaults.maxProjects,
        maxMembers: row?.max_members ?? defaults.maxMembers,
        dailyCredits: row?.daily_credits ?? defaults.dailyCredits,
        monthlyCredits: row?.monthly_credits ?? defaults.monthlyCredits,
        maxFileSize: row?.max_file_size ?? defaults.maxFileSize,
        customDomains: row?.custom_domains ?? defaults.customDomains,
        analytics: row?.analytics ?? defaults.analytics,
        prioritySupport: row?.priority_support ?? defaults.prioritySupport,
      };
    }

    planLimitsCache = result;
    planLimitsCacheTime = Date.now();
    return result as Record<WorkspacePlan, PlanLimits>;
  } catch (err) {
    console.error("[getEffectivePlanLimits] DB error, falling back to defaults:", err);
    return PLAN_LIMITS;
  }
}
