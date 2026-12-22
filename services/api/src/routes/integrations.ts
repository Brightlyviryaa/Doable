// What needs the code of the services. The rest is in rigo-api.
import { Hono } from "hono";
import { sql } from "../db/index.js";
import { workspaceQueries } from "@doable/db";
import { authMiddleware, type AuthEnv } from "../middleware/auth.js";
import { platformAdminMiddleware } from "../middleware/platform-admin.js";
import { credentialVault } from "../integrations/credential-vault.js";
import { getIntegration } from "../integrations/registry/index.js";
import { getIntegrationActions } from "../integrations/runner.js";
import { resolveAuth } from "../integrations/runner-helpers.js";
import { xray } from "../integrations/xray.js";

const workspaces = workspaceQueries(sql);

export const integrationRoutes = new Hono<AuthEnv>({ strict: false });

async function requireMember(workspaceId: string, userId: string): Promise<string | null> {
  const role = await workspaces.getMemberRole(workspaceId, userId);
  if (!role) return "Not a member of this workspace";
  return null;
}

// GET /integrations/catalog/:id/actions
integrationRoutes.get("/integrations/catalog/:id/actions", async (c) => {
  const id = c.req.param("id");
  const def = getIntegration(id);

  if (!def) {
    return c.json({ error: "Integration not found" }, 404);
  }

  try {
    const actions = await getIntegrationActions(id);
    return c.json({ data: actions });
  } catch (err) {
    return c.json({
      error: `Failed to load actions: ${err instanceof Error ? err.message : String(err)}`,
    }, 500);
  }
});

// POST /integrations/connections/:id/test
integrationRoutes.post("/integrations/connections/:id/test", authMiddleware, async (c) => {
  const userId = c.get("userId");
  const connectionId = c.req.param("id");

  const [row] = await sql`
    SELECT * FROM integration_connections WHERE id = ${connectionId}
  `;

  if (!row) {
    return c.json({ error: "Connection not found" }, 404);
  }

  const err = await requireMember(row.workspace_id, userId);
  if (err) return c.json({ error: err }, 403);

  const def = getIntegration(row.integration_id);
  if (!def) {
    return c.json({ error: "Integration definition not found" }, 404);
  }

  try {
    const credentials = await credentialVault.decrypt(connectionId) as Record<string, unknown> | null;

    if (!credentials) {
      await credentialVault.updateStatus(connectionId, "error", "Credentials not found or corrupted");
      return c.json({ data: { success: false, message: "Credentials not found", integrationId: row.integration_id } });
    }

    let valid = true;
    let message = "Connection is active";

    // Quick validation: try a lightweight API call for known providers
    if (def.authType === "oauth2") {
      if (!credentials.access_token) {
        valid = false;
        message = "No access token found. Try reconnecting.";
      } else if (row.integration_id === "gmail") {
        const res = await fetch("https://www.googleapis.com/gmail/v1/users/me/profile", {
          headers: { Authorization: `Bearer ${credentials.access_token}` },
        });
        if (res.ok) {
          const profile = await res.json() as Record<string, unknown>;
          message = `Connected as ${profile.emailAddress ?? "unknown"}`;
        } else if (res.status === 401) {
          valid = false;
          message = "Access token expired. Try reconnecting.";
        } else {
          valid = false;
          message = `Gmail API returned ${res.status}`;
        }
      }
    } else if (def.authType === "custom_auth" && row.integration_id === "supabase") {
      const url = credentials.url as string;
      const apiKey = credentials.apiKey as string;
      if (!url || !apiKey) {
        valid = false;
        message = "Missing project URL or API key.";
      } else {
        try {
          const res = await fetch(`${url}/rest/v1/`, {
            headers: { apikey: apiKey, Authorization: `Bearer ${apiKey}` },
          });
          if (res.ok) {
            message = `Connected to ${url.replace("https://", "").replace(".supabase.co", "")}`;
          } else {
            valid = false;
            message = `Supabase API returned ${res.status}: ${res.statusText}`;
          }
        } catch (e) {
          valid = false;
          message = `Cannot reach Supabase: ${e instanceof Error ? e.message : String(e)}`;
        }
      }
    } else if (def.authType === "secret_text" && row.integration_id === "google_gemini") {
      // Explicit validation for Google Gemini API keys
      const apiKey = (credentials.apiKey ?? credentials.auth ?? credentials.token) as string | undefined;
      if (!apiKey) {
        valid = false;
        message = "Missing API key.";
      } else {
        try {
          const res = await fetch(
            "https://generativelanguage.googleapis.com/v1beta/models?key=" + encodeURIComponent(apiKey),
            { headers: { "Accept": "application/json" } },
          );
          if (res.ok) {
            message = "Gemini API key is valid";
          } else if (res.status === 400 || res.status === 401 || res.status === 403) {
            valid = false;
            const body = await res.text().catch(() => "");
            message = `Invalid or unauthorized Gemini API key (HTTP ${res.status})${body ? `: ${body.slice(0, 200)}` : ""}`;
          } else {
            valid = false;
            message = `Gemini API returned HTTP ${res.status}`;
          }
        } catch (e) {
          valid = false;
          message = `Cannot reach Gemini API: ${e instanceof Error ? e.message : String(e)}`;
        }
      }
    }

    // Try piece's validate method if available
    try {
      const mod = await import(def.piecePackage);
      const firstKey = Object.keys(mod)[0];
      const piece = mod.default ?? (firstKey ? mod[firstKey] : undefined);
      if (piece?.auth?.validate) {
        const resolved = resolveAuth(def.authType, credentials);
        const result = await piece.auth.validate({ auth: resolved });
        if (result?.valid === false) {
          valid = false;
          message = result?.error ?? "Validation failed";
        }
      }
    } catch {
      // Piece loading/validation is optional — don't fail the test
    }

    await credentialVault.updateStatus(connectionId, valid ? "active" : "error", valid ? undefined : message);

    return c.json({
      data: {
        success: valid,
        message,
        integrationId: row.integration_id,
      },
    });
  } catch (err) {
    const errorMsg = err instanceof Error ? err.message : String(err);

    await credentialVault.updateStatus(connectionId, "error", errorMsg);

    return c.json({
      data: {
        success: false,
        message: errorMsg,
        integrationId: row.integration_id,
      },
    });
  }
});

// ─── X-Ray: Integration Observability Endpoints ──────────

integrationRoutes.get("/xray/active", authMiddleware, platformAdminMiddleware, async (c) => {
  return c.json({ data: xray.getActive() });
});

integrationRoutes.get("/xray/stuck", authMiddleware, platformAdminMiddleware, async (c) => {
  const threshold = Number(c.req.query("threshold") || 30000);
  return c.json({ data: xray.getStuck(threshold) });
});

integrationRoutes.get("/xray/stats", authMiddleware, platformAdminMiddleware, async (c) => {
  return c.json({ data: xray.getAllStats() });
});

integrationRoutes.get("/xray/stats/:integrationId", authMiddleware, platformAdminMiddleware, async (c) => {
  const id = c.req.param("integrationId");
  const stats = xray.getStats(id);
  if (!stats) return c.json({ data: null });
  return c.json({ data: stats });
});

integrationRoutes.get("/xray/history/:integrationId", authMiddleware, platformAdminMiddleware, async (c) => {
  const id = c.req.param("integrationId");
  const limit = Math.min(Number(c.req.query("limit") || 20), 100);
  return c.json({ data: xray.getHistory(id, limit) });
});

integrationRoutes.get("/xray/call/:callId", authMiddleware, platformAdminMiddleware, async (c) => {
  const call = xray.getCall(c.req.param("callId"));
  if (!call) return c.json({ error: "Call not found" }, 404);
  return c.json({ data: call });
});

// ─── X-Ray: Span Tracing (docore + dovault) ──────────────

integrationRoutes.get("/xray/spans", authMiddleware, platformAdminMiddleware, async (c) => {
  const source = c.req.query("source") as "docore" | "dovault" | undefined;
  const name = c.req.query("name");
  const limit = Math.min(Number(c.req.query("limit") || 50), 200);
  return c.json({ data: xray.getSpans({ source, name: name || undefined, limit }) });
});

integrationRoutes.get("/xray/spans/stats", authMiddleware, platformAdminMiddleware, async (c) => {
  return c.json({ data: xray.getSpanStats() });
});
