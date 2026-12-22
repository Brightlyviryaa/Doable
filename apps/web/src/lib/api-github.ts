import { apiFetch } from "./api-core";

// ─── GitHub Types ──────────────────────────────────────────

export interface ApiGitHubUserStatus {
  connected: boolean;
  githubUsername: string | null;
  tokenExpired?: boolean;
}

export interface ApiGitHubRepo {
  id: number;
  name: string;
  fullName: string;
  private: boolean;
  htmlUrl: string;
  defaultBranch: string;
  description: string | null;
}

// ─── GitHub API Methods ────────────────────────────────────

export async function apiGitHubUserStatus(): Promise<{ data: ApiGitHubUserStatus }> {
  return apiFetch("/github/status");
}

export async function apiGitHubListRepos(): Promise<{ data: ApiGitHubRepo[] }> {
  return apiFetch("/github/repos");
}

export async function apiGitHubDisconnect(): Promise<{ data: { disconnected: true } }> {
  return apiFetch("/github/disconnect", { method: "DELETE" });
}

export async function apiImportGitHubRepo(
  projectId: string,
  repoOwner: string,
  repoName: string,
  branch: string
): Promise<{
  data: { filesChanged: number; commitSha: string };
  // Gap #7: backend sets this when the imported app uses Supabase but no
  // Supabase connection exists yet → the UI should prompt the user to connect.
  supabaseSetupRequired?: boolean;
}> {
  return apiFetch(`/projects/${projectId}/github/import`, {
    method: "POST",
    body: JSON.stringify({ repoOwner, repoName, branch }),
  });
}

/** Goes to GitHub, which comes back to /connect/github, which goes to `returnTo`. */
export async function connectGitHub(returnTo: string): Promise<void> {
  const { data } = await apiFetch<{ data: { url: string } }>("/github/connect", {
    method: "POST",
    body: JSON.stringify({ returnTo }),
  });
  window.location.href = data.url;
}

export async function finishConnectingGitHub(code: string, state: string): Promise<{ returnTo: string }> {
  const { data } = await apiFetch<{ data: { returnTo: string } }>("/github/connect/finish", {
    method: "POST",
    body: JSON.stringify({ code, state }),
  });
  return data;
}
