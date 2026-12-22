import { getIntegration } from "./registry/index.js";
import { credentialVault } from "./credential-vault.js";
import type { OAuth2TokenData } from "./types.js";

// rigo-api gets access to services; here it is only renewed.

export async function refreshOAuth2Token(connectionId: string): Promise<void> {
  const creds = await credentialVault.decrypt(connectionId) as OAuth2TokenData | null;
  if (!creds) throw new Error("Connection not found");
  if (!creds.refresh_token) throw new Error("No refresh token available");

  // Check if actually expired (15-minute buffer)
  const now = Math.floor(Date.now() / 1000);
  const expiresAt = (creds.claimed_at ?? 0) + (creds.expires_in ?? 3600);
  if (now + 900 < expiresAt) return; // Not expired yet

  // Find the integration to get OAuth config
  // We need to query the connection to get the integration_id
  const { sql } = await import("../db/index.js");
  const [connRow] = await sql`SELECT integration_id FROM integration_connections WHERE id = ${connectionId}`;
  if (!connRow) throw new Error("Connection not found");

  const def = getIntegration(connRow.integration_id);
  if (!def?.oauth2Config) throw new Error("Not an OAuth2 integration");
  const oauth = def.oauth2Config;

  const body: Record<string, string> = {
    grant_type: "refresh_token",
    refresh_token: creds.refresh_token,
    client_id: creds.client_id,
    client_secret: creds.client_secret,
  };

  const headers: Record<string, string> = {
    "Content-Type": "application/x-www-form-urlencoded",
    Accept: "application/json",
  };

  if (oauth.authorizationMethod === "HEADER") {
    headers.Authorization = `Basic ${Buffer.from(`${creds.client_id}:${creds.client_secret}`).toString("base64")}`;
    delete body.client_id;
    delete body.client_secret;
  }

  const res = await fetch(creds.token_url ?? oauth.tokenUrl, {
    method: "POST",
    headers,
    body: new URLSearchParams(body),
  });
  const data = await res.json() as Record<string, unknown>;

  if (data.error === "invalid_grant") {
    await credentialVault.updateStatus(connectionId, "revoked", "Token revoked. Please reconnect.");
    throw new Error("Integration token revoked. Please reconnect.");
  }

  if (data.error) {
    throw new Error((data.error_description ?? data.error) as string);
  }

  // Merge: only overwrite non-null values (preserve refresh_token if not returned)
  const updated = { ...creds };
  if (data.access_token) updated.access_token = data.access_token as string;
  if (data.refresh_token) updated.refresh_token = data.refresh_token as string;
  if (data.expires_in) updated.expires_in = data.expires_in as number;
  updated.claimed_at = Math.floor(Date.now() / 1000);
  if (data.scope) updated.data.scope = data.scope;

  await credentialVault.update(connectionId, updated);
}
