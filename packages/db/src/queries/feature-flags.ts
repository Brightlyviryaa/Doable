import type postgres from "postgres";

export function featureFlagQueries(sql: postgres.Sql) {
  return {
    // ─── Platform Admin ────────────────────────────────────
    async isPlatformAdmin(userId: string): Promise<boolean> {
      const [user] = await sql<{ is_platform_admin: boolean }[]>`
        SELECT is_platform_admin FROM users WHERE id = ${userId}
      `;
      return user?.is_platform_admin ?? false;
    },
  };
}
