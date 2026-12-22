import type postgres from "postgres";
import type { UserRow } from "../types.js";

export interface SignupApprovalConfig {
  enabled: boolean;
  pending_message: string;
}

export const DEFAULT_PENDING_MESSAGE =
  "Doable is invite-only right now. You have successfully signed up to be on the list and you will receive your surprise to enjoy it very soon.";

export function signupApprovalQueries(sql: postgres.Sql) {
  return {
    async getConfig(): Promise<SignupApprovalConfig> {
      try {
        const [row] = await sql<{ value: unknown }[]>`
          SELECT value FROM platform_config WHERE key = 'signup_approval'
        `;
        let parsed: unknown = row?.value ?? null;
        if (typeof parsed === "string") {
          try { parsed = JSON.parse(parsed); } catch { /* ignore */ }
        }
        if (parsed && typeof parsed === "object") {
          const p = parsed as Partial<SignupApprovalConfig>;
          return {
            enabled: p.enabled === true,
            pending_message: typeof p.pending_message === "string" && p.pending_message.trim().length > 0
              ? p.pending_message
              : DEFAULT_PENDING_MESSAGE,
          };
        }
      } catch {
        // platform_config may not exist yet on a fresh DB pre-migration
      }
      return { enabled: false, pending_message: DEFAULT_PENDING_MESSAGE };
    },

    async setStatus(
      userId: string,
      status: "approved" | "pending" | "rejected"
    ): Promise<UserRow | undefined> {
      const [user] = await sql<UserRow[]>`
        UPDATE users
        SET approval_status = ${status}, updated_at = now()
        WHERE id = ${userId}
        RETURNING *
      `;
      return user;
    },

    async isEmailBlocked(email: string): Promise<boolean> {
      try {
        const [row] = await sql<{ email: string }[]>`
          SELECT email FROM blocked_signup_emails WHERE email = ${email.toLowerCase()}
        `;
        return !!row;
      } catch {
        return false;
      }
    },
  };
}
