import type postgres from "postgres";
import type { PasswordResetTokenRow } from "../types.js";

export function securityQueries(sql: postgres.Sql) {
  return {
    // ─── Password Reset Tokens ─────────────────────────────────

    async createPasswordResetToken(data: {
      userId: string;
      tokenHash: string;
      expiresAt: Date;
    }): Promise<PasswordResetTokenRow> {
      // Invalidate any existing unused tokens for this user
      await sql`
        DELETE FROM password_reset_tokens
        WHERE user_id = ${data.userId} AND used_at IS NULL
      `;
      const [token] = await sql<PasswordResetTokenRow[]>`
        INSERT INTO password_reset_tokens (user_id, token_hash, expires_at)
        VALUES (${data.userId}, ${data.tokenHash}, ${data.expiresAt})
        RETURNING *
      `;
      return token!;
    },

    async findValidResetToken(
      tokenHash: string
    ): Promise<PasswordResetTokenRow | undefined> {
      const [token] = await sql<PasswordResetTokenRow[]>`
        SELECT * FROM password_reset_tokens
        WHERE token_hash = ${tokenHash}
          AND expires_at > now()
          AND used_at IS NULL
      `;
      return token;
    },

    async markResetTokenUsed(tokenHash: string): Promise<void> {
      await sql`
        UPDATE password_reset_tokens
        SET used_at = now()
        WHERE token_hash = ${tokenHash}
      `;
    },
  };
}
