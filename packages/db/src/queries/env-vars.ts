import type postgres from "postgres";
// Envelope-encryption helpers live in the API package. The routes that write
// these rows are in crates/rigo-api (routes/env_vars.rs, vault.rs).
import { decryptForWorkspace } from "../../../../services/api/src/lib/envelope-crypto.js";
import { getEncryptionKey } from "../secrets.js";

// ─── Queries ──────────────────────────────────────────────

export function envVarQueries(sql: postgres.Sql) {
  const ENCRYPTION_KEY = getEncryptionKey();

  return {
    // ── Resolve merged vars for a project + target ────────
    // Returns decrypted values — INTERNAL USE ONLY (dev server, build, deploy)
    async resolveForProject(
      workspaceId: string,
      projectId: string,
      target: "development" | "preview" | "production",
    ): Promise<Record<string, string>> {
      // Auto-detect format on read. envelope_v1 rows decrypt via workspace DEK,
      // pgp_sym rows via the legacy ENCRYPTION_KEY.
      const rows = await sql<Array<{
        key: string;
        credentials_format: string;
        envelope_blob: string | null;
        pgp_value: string | null;
      }>>`
        SELECT DISTINCT ON (key)
          key,
          credentials_format,
          CASE WHEN credentials_format = 'envelope_v1'
               THEN encode(value_encrypted, 'base64') ELSE NULL END AS envelope_blob,
          CASE WHEN credentials_format = 'envelope_v1'
               THEN NULL
               ELSE pgp_sym_decrypt(value_encrypted, ${ENCRYPTION_KEY}) END AS pgp_value
        FROM env_vars
        WHERE workspace_id = ${workspaceId}
          AND (project_id IS NULL OR project_id = ${projectId})
          AND (target = ${target} OR target = 'all')
        ORDER BY key, project_id NULLS LAST
      `;
      const result: Record<string, string> = {};
      for (const r of rows) {
        if (r.credentials_format === "envelope_v1" && r.envelope_blob) {
          result[r.key] = (await decryptForWorkspace(workspaceId, r.envelope_blob)).toString("utf8");
        } else if (r.pgp_value !== null) {
          result[r.key] = r.pgp_value;
        }
      }
      return result;
    },
  };
}
