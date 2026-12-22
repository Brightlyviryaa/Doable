import { sql } from "../db/index.js";
import type { DecryptedConnection, IntegrationConnection } from "./types.js";
import { ENCRYPTION_KEY } from "../lib/secrets.js";
import { encryptForWorkspace, decryptForWorkspace } from "../lib/envelope-crypto.js";

// ─── Envelope rollout flag ─────────────────────────────────
// When DOABLE_ENVELOPE_ENCRYPTION=1, new writes use per-workspace DEK envelope
// encryption (envelope_v1). Reads always auto-detect via credentials_format so
// legacy rows keep working regardless of the flag.
function useEnvelope(): boolean {
  return process.env.DOABLE_ENVELOPE_ENCRYPTION === "1";
}

export const credentialVault = {
  /**
   * Get and decrypt credentials for an integration
   */
  async get(userId: string, integrationId: string, workspaceId: string, projectId?: string): Promise<DecryptedConnection | null> {
    // Guard against an empty userId: `integration_connections.user_id` is a uuid
    // column, so binding `""` as a `user_id = ${userId}` parameter fails with
    // Postgres 22P02 (invalid input syntax for type uuid: "") and Hono returns
    // 500 to the caller. The preview `/preview/:id/__doable/token` endpoint
    // legitimately mints a JWT without a userId when the viewer can't be
    // identified — those requests must still be able to reach workspace/project
    // scoped connections. Omit the user-scope predicates entirely when userId
    // is empty; the OR chain still resolves via `scope = 'workspace'` (and
    // project-scope when projectId is provided).
    const hasUserId = typeof userId === "string" && userId.length > 0;
    const [row] = await sql`
      SELECT ic.*,
             CASE
               WHEN ic.credentials_format = 'envelope_v1'
                 THEN encode(ic.credentials_encrypted, 'base64')
               ELSE pgp_sym_decrypt(ic.credentials_encrypted, ${ENCRYPTION_KEY})
             END as credentials_decrypted
      FROM integration_connections ic
      WHERE ic.integration_id = ${integrationId}
        AND ic.workspace_id = ${workspaceId}
        AND ic.status = 'active'
        AND (
          ${hasUserId ? sql`ic.user_id = ${userId} OR` : sql``}
          ic.scope = 'workspace'
          ${projectId ? sql`OR (ic.scope = 'project' AND ic.project_id = ${projectId})` : sql``}
        )
      ORDER BY
        CASE
          ${hasUserId ? sql`WHEN ic.user_id = ${userId} THEN 0` : sql``}
          WHEN ic.scope = 'project' THEN 1
          ELSE 2 END,
        ic.updated_at DESC
      LIMIT 1
    `;
    if (!row) return null;

    const { credentials_encrypted, credentials_decrypted, ...rest } = row;
    const format = (rest.credentials_format ?? "pgp_sym") as "pgp_sym" | "envelope_v1";

    let credJson: string;
    if (format === "envelope_v1") {
      const plaintext = await decryptForWorkspace(workspaceId, credentials_decrypted as string);
      credJson = plaintext.toString("utf8");
    } else {
      credJson = credentials_decrypted as string;
    }

    return {
      ...rest,
      credentials: JSON.parse(credJson),
    } as DecryptedConnection;
  },

  /**
   * Get all effective connections for a scope (workspace + project + user)
   */
  async getEffective(workspaceId: string, projectId?: string, userId?: string): Promise<IntegrationConnection[]> {
    // Returns connections that apply: workspace-scope + project-scope (if projectId) + user-scope (if userId)
    // Order: integration_id groups → scope DESC (project > user > workspace) → updated_at DESC
    // so the vault-bridge dedup picks the most recently updated connection per integration.
    const rows = await sql`
      SELECT * FROM integration_connections
      WHERE workspace_id = ${workspaceId}
        AND status = 'active'
        AND (
          scope = 'workspace'
          ${projectId ? sql`OR (scope = 'project' AND project_id = ${projectId})` : sql``}
          ${userId ? sql`OR (scope = 'user' AND user_id = ${userId})` : sql``}
        )
      ORDER BY integration_id, scope DESC, updated_at DESC
    `;
    return rows as unknown as IntegrationConnection[];
  },

  /**
   * Update credentials (re-encrypt)
   */
  async update(connectionId: string, credentials: unknown): Promise<void> {
    const credJson = JSON.stringify(credentials);

    if (useEnvelope()) {
      // Need the workspace_id to derive the DEK.
      const [conn] = await sql<{ workspace_id: string }[]>`
        SELECT workspace_id FROM integration_connections WHERE id = ${connectionId}
      `;
      if (!conn) return;
      const blob = await encryptForWorkspace(conn.workspace_id, credJson);
      await sql`
        UPDATE integration_connections
        SET credentials_encrypted = decode(${blob}, 'base64'),
            credentials_format = 'envelope_v1',
            updated_at = now()
        WHERE id = ${connectionId}
      `;
      return;
    }

    await sql`
      UPDATE integration_connections
      SET credentials_encrypted = pgp_sym_encrypt(${credJson}, ${ENCRYPTION_KEY}),
          credentials_format = 'pgp_sym',
          updated_at = now()
      WHERE id = ${connectionId}
    `;
  },

  /**
   * Update connection status
   */
  async updateStatus(connectionId: string, status: string, errorMessage?: string): Promise<void> {
    await sql`
      UPDATE integration_connections
      SET status = ${status},
          error_message = ${errorMessage ?? null},
          updated_at = now()
      WHERE id = ${connectionId}
    `;
  },

  /**
   * Decrypt raw credentials
   */
  async decrypt(connectionId: string): Promise<unknown> {
    const [row] = await sql`
      SELECT workspace_id,
             credentials_format,
             CASE
               WHEN credentials_format = 'envelope_v1'
                 THEN encode(credentials_encrypted, 'base64')
               ELSE pgp_sym_decrypt(credentials_encrypted, ${ENCRYPTION_KEY})
             END as decrypted
      FROM integration_connections
      WHERE id = ${connectionId}
    `;
    if (!row) return null;

    const format = (row.credentials_format ?? "pgp_sym") as "pgp_sym" | "envelope_v1";
    if (format === "envelope_v1") {
      const plaintext = await decryptForWorkspace(row.workspace_id as string, row.decrypted as string);
      return JSON.parse(plaintext.toString("utf8"));
    }
    return JSON.parse(row.decrypted as string);
  },

};
