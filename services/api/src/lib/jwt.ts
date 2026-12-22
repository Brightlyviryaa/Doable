// Tokens are made in crates/rigo-api.
import * as jose from "jose";
import { JWT_SECRET as JWT_SECRET_RAW, JWT_ISSUER } from "./secrets.js";

export interface AccessTokenPayload {
  sub: string;
  email: string;
  iat: number;
  exp: number;
}

const JWT_SECRET = new TextEncoder().encode(JWT_SECRET_RAW);

/**
 * Verify and decode an access token.
 *
 * Pins the accepted JWS algorithm to HS256. Without this, `jose.jwtVerify`
 * accepts any symmetric HMAC algorithm (HS384/HS512) when handed a symmetric
 * key — letting an attacker who knows JWT_SECRET present a token under an
 * algorithm we never signed with. We always sign with HS256, so tightening verify to HS256-only closes the
 * algorithm-confusion vector surfaced by R14 bulk TC sweep (TC-SEC-JWT-005).
 */
export async function verifyAccessToken(
  token: string
): Promise<AccessTokenPayload> {
  const { payload } = await jose.jwtVerify(token, JWT_SECRET, {
    issuer: JWT_ISSUER,
    algorithms: ["HS256"],
  });
  // The token issued before the MFA step has the same key and issuer. It must
  // not open anything, or a password alone would be enough.
  if (payload.purpose !== undefined) throw new Error("Not an access token");
  return payload as unknown as AccessTokenPayload;
}
