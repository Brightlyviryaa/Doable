/**
 * Who is signed in to an app that a user made. The accounts are in
 * crates/rigo-api/src/routes/app_accounts.rs; this only reads their tokens, for
 * the database of the app (see routes/app-data.ts).
 */
import type { Context } from "hono";
import { jwtVerify } from "jose";
import { JWT_SECRET } from "./secrets.js";

const SECRET = new TextEncoder().encode(JWT_SECRET);
const COOKIE_NAME = "doable_app_session";

interface AppSessionClaims {
  sub: string; // app end-user id
  projectId: string;
  email: string;
  name?: string;
  adm?: boolean; // admin: may run elevated (cross-user) reads for dashboards
  kind: "app-session";
}

/** Verify an app-session token and confirm it belongs to `projectId`. */
export async function verifyAppSession(
  token: string,
  projectId: string,
): Promise<AppSessionClaims | null> {
  try {
    const { payload } = await jwtVerify(token, SECRET);
    if (payload.kind !== "app-session") return null;
    if (payload.projectId !== projectId) return null;
    if (typeof payload.sub !== "string" || !payload.sub) return null;
    return payload as unknown as AppSessionClaims;
  } catch {
    return null;
  }
}

/** Read the app-session token from the header (SDK path) or cookie (reload path). */
export function readAppSessionToken(c: Context): string | undefined {
  const header = c.req.header("x-doable-app-session");
  if (header) return header.trim();
  const cookie = (c.req.header("Cookie") ?? "").match(
    new RegExp(`(?:^|;\\s*)${COOKIE_NAME}=([^;]+)`),
  );
  return cookie?.[1];
}
