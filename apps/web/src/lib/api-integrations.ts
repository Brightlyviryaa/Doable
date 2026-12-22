import { apiFetch } from "./api-core";

/** A service that was connected, or an account in which something is to choose. */
export interface ConnectedIntegration {
  integrationId: string;
  displayName: string;
  logoUrl?: string;
  label?: string;
  session?: string;
  resources?: Array<{ id: string; name: string; description?: string }>;
}

/** Finishes connecting a service, with what it sent back. */
export async function finishConnectingIntegration(code: string, state: string): Promise<ConnectedIntegration> {
  const res = await apiFetch<{ data: ConnectedIntegration }>("/integrations/oauth/finish", {
    method: "POST",
    body: JSON.stringify({ code, state }),
  });
  return res.data;
}

export async function chooseForIntegration(session: string, resourceId: string): Promise<ConnectedIntegration> {
  const res = await apiFetch<{ data: ConnectedIntegration }>("/integrations/oauth/choose", {
    method: "POST",
    body: JSON.stringify({ session, resourceId }),
  });
  return res.data;
}
