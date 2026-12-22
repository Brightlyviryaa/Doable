/**
 * Who calls the data plane of an app (see app-data.ts, app-auth.ts and
 * ai-proxy.ts): a preview with a project JWT, or a published app with a key.
 * The connectors themselves are in crates/rigo-api/src/routes/app_calls.rs.
 */

import type { Context } from "hono";
import { createHash, randomBytes } from "node:crypto";

import { sql } from "../db/index.js";
import { verifyProjectJwt } from "../auth/project-jwt.js";
import { PROJECT_JWT_SECRET } from "../lib/secrets.js";

// ─── Config ─────────────────────────────────────────────

const RATE_LIMIT_WINDOW_MS = 60_000;
const RATE_LIMIT_MAX_JWT = 600;     // per project per minute (preview)
const RATE_LIMIT_MAX_API_KEY = 1200; // per project per minute (deployed, server key)

// ─── In-memory state ────────────────────────────────────

interface RateBucket {
  windowStart: number;
  count: number;
}
const rateBuckets = new Map<string, RateBucket>();

// ─── Auth resolution ────────────────────────────────────

export interface ResolvedAuth {
  projectId: string;
  workspaceId: string;
  userId: string;
  authMode: "jwt" | "api-key";
  rateLimit: number;
  allowedTools: string[] | null; // null = unrestricted
  /** API-key tier when authMode === "api-key" (server keys get higher limits / DDL access). */
  tier?: "client" | "server";
}

/**
 * Resolve the caller's project/workspace/user from the bearer token.
 * Exported verbatim for reuse by the per-app-db data plane
 * (services/api/src/routes/app-data.ts) — the single source of truth for
 * data-surface auth. projectId/userId are server-resolved from the credential,
 * never read from the request body (PRD per-app-db 04 §S3).
 */
export async function resolveAuth(c: Context): Promise<ResolvedAuth | Response> {
  const auth = c.req.header("authorization");
  if (!auth?.startsWith("Bearer ")) {
    return jsonError(c, 401, "UNAUTHORIZED", "Missing Authorization: Bearer <token>");
  }

  const token = auth.slice(7);

  // ── API Key path (dpk_*) ──
  if (token.startsWith("dpk_")) {
    const keyHash = createHash("sha256").update(token).digest("hex");
    const [row] = await sql`
      SELECT pak.project_id, pak.tier, pak.created_by,
             pak.allowed_tools, pak.allowed_origins,
             p.workspace_id
      FROM project_api_keys pak
      JOIN projects p ON p.id = pak.project_id
      WHERE pak.key_hash = ${keyHash}
        AND pak.revoked_at IS NULL
      LIMIT 1
    `;
    if (!row) {
      return jsonError(c, 401, "UNAUTHORIZED", "Invalid API key");
    }

    // Origin binding: if allowed_origins is set, verify the request comes from an allowed domain.
    // This prevents stolen keys from being used from arbitrary origins (curl, attacker sites).
    const allowedOrigins = Array.isArray(row.allowed_origins) ? row.allowed_origins as string[] : null;
    if (allowedOrigins !== null && allowedOrigins.length > 0) {
      const origin = c.req.header("origin") ?? "";
      const referer = c.req.header("referer") ?? "";
      const requestOrigin = origin || (referer ? new URL(referer).origin : "");

      // If no origin/referer at all (curl, server-to-server), block it for client keys.
      // Server-tier keys skip origin check (they're meant for backend use).
      if (row.tier !== "server") {
        if (!requestOrigin) {
          return jsonError(c, 403, "ORIGIN_REQUIRED",
            "This API key requires browser origin. Use a server-tier key for backend calls.");
        }
        const originHost = requestOrigin.replace(/^https?:\/\//, "").replace(/:\d+$/, "");
        const isAllowed = allowedOrigins.some((allowed: string) => {
          const pattern = allowed.replace(/^https?:\/\//, "").replace(/:\d+$/, "").replace(/^\*\./, "");
          return originHost === pattern || originHost.endsWith("." + pattern);
        });
        if (!isAllowed) {
          return jsonError(c, 403, "ORIGIN_NOT_ALLOWED",
            `Request origin "${originHost}" is not in this key's allowed origins.`);
        }
      }
    }

    // Touch last_used_at (fire-and-forget)
    sql`UPDATE project_api_keys SET last_used_at = now() WHERE key_hash = ${keyHash}`.catch(() => {});

    return {
      projectId: row.project_id as string,
      workspaceId: row.workspace_id as string,
      userId: row.created_by as string, // credentials resolved for the key creator
      authMode: "api-key",
      tier: row.tier === "server" ? "server" : "client",
      rateLimit: row.tier === "server" ? RATE_LIMIT_MAX_API_KEY : RATE_LIMIT_MAX_JWT,
      allowedTools: Array.isArray(row.allowed_tools) ? row.allowed_tools as string[] : null,
    };
  }

  // ── JWT path ──
  try {
    const claims = await verifyProjectJwt(token, PROJECT_JWT_SECRET);
    if (claims.kind !== "connector-proxy") {
      return jsonError(c, 401, "UNAUTHORIZED", "Wrong JWT kind");
    }
    return {
      projectId: claims.projectId,
      workspaceId: claims.workspaceId,
      userId: claims.userId ?? "",
      authMode: "jwt",
      rateLimit: RATE_LIMIT_MAX_JWT,
      allowedTools: null, // JWTs are short-lived, no tool restriction needed
    };
  } catch (err) {
    return jsonError(c, 401, "UNAUTHORIZED", "Invalid or expired token");
  }
}

// ─── API Key Management Helpers (exported for routes) ───

export function generateProjectApiKey(tier: "client" | "server"): { key: string; hash: string; prefix: string } {
  const random = randomBytes(24).toString("base64url"); // 32 chars
  const prefix = tier === "server" ? "dpk_s_" : "dpk_c_";
  const key = `${prefix}${random}`;
  const hash = createHash("sha256").update(key).digest("hex");
  return { key, hash, prefix: key.slice(0, 8) };
}

// ─── Helpers ────────────────────────────────────────────

/**
 * Per-project connector settings cache (from projects.connector_settings JSONB).
 * TTL: 60s to avoid hammering DB on every request.
 */
interface ConnectorSettings {
  rateLimitPerMinute: number | null; // null = use default, 0 = disabled
}
const settingsCache = new Map<string, { settings: ConnectorSettings; loadedAt: number }>();
const SETTINGS_CACHE_TTL_MS = 60_000;

async function getProjectConnectorSettings(projectId: string): Promise<ConnectorSettings> {
  const cached = settingsCache.get(projectId);
  if (cached && Date.now() - cached.loadedAt < SETTINGS_CACHE_TTL_MS) {
    return cached.settings;
  }
  const [row] = await sql<{ connector_settings: Record<string, unknown> }[]>`
    SELECT connector_settings FROM projects WHERE id = ${projectId} LIMIT 1
  `;
  const raw = row?.connector_settings ?? {};
  const settings: ConnectorSettings = {
    rateLimitPerMinute: typeof raw.rateLimitPerMinute === "number" ? raw.rateLimitPerMinute : null,
  };
  settingsCache.set(projectId, { settings, loadedAt: Date.now() });
  return settings;
}

/**
 * Resolve effective rate limit for a project.
 * Priority: project setting > auth-mode default.
 * Setting of 0 disables rate limiting entirely.
 */
export async function getEffectiveRateLimit(projectId: string, authModeDefault: number): Promise<number | null> {
  const settings = await getProjectConnectorSettings(projectId);
  if (settings.rateLimitPerMinute === 0) return null; // disabled
  if (settings.rateLimitPerMinute !== null) return settings.rateLimitPerMinute;
  return authModeDefault;
}

export function rateLimitOk(projectId: string, max: number | null): boolean {
  if (max === null) return true; // rate limiting disabled for this project
  const now = Date.now();
  const bucket = rateBuckets.get(projectId);
  if (!bucket || now - bucket.windowStart > RATE_LIMIT_WINDOW_MS) {
    rateBuckets.set(projectId, { windowStart: now, count: 1 });
    return true;
  }
  bucket.count += 1;
  return bucket.count <= max;
}

function jsonError(
  c: Context,
  status: number,
  code: string,
  detail?: string,
) {
  return c.json(
    { success: false, error: { code, message: detail ?? code } },
    status as never,
  );
}
