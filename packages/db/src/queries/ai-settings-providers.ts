import type postgres from "postgres";
import type { AiProviderRow } from "../types.js";

export function aiSettingsProviderQueries(sql: postgres.Sql, encryptionKey: string) {
  const ENCRYPTION_KEY = encryptionKey;
  return {
    // ─── GitHub Copilot Accounts ──────────────────────────────

    async getCopilotAccountToken(id: string): Promise<string | null> {
      const [row] = await sql<{ token: string }[]>`
        SELECT pgp_sym_decrypt(encrypted_token::bytea, ${ENCRYPTION_KEY}) AS token
        FROM github_copilot_accounts
        WHERE id = ${id} AND is_valid = true
      `;
      return row?.token ?? null;
    },

    // ─── AI Providers ─────────────────────────────────────────

    async getProviderWithKey(id: string): Promise<{
      row: AiProviderRow;
      apiKey: string | null;
      bearerToken: string | null;
    } | null> {
      const [row] = await sql<(AiProviderRow & { decrypted_api_key: string | null; decrypted_bearer_token: string | null })[]>`
        SELECT *,
          CASE WHEN encrypted_api_key IS NOT NULL
            THEN pgp_sym_decrypt(encrypted_api_key::bytea, ${ENCRYPTION_KEY})
            ELSE NULL END AS decrypted_api_key,
          CASE WHEN encrypted_bearer_token IS NOT NULL
            THEN pgp_sym_decrypt(encrypted_bearer_token::bytea, ${ENCRYPTION_KEY})
            ELSE NULL END AS decrypted_bearer_token
        FROM ai_providers
        WHERE id = ${id} AND is_valid = true
      `;
      if (!row) return null;
      return {
        row,
        apiKey: row.decrypted_api_key,
        bearerToken: row.decrypted_bearer_token,
      };
    },
  };
}