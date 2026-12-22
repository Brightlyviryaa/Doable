"use client";

import { useState, useCallback, useEffect, useRef } from "react";
import type {
  GitHubRepo,
  SyncStatus,
  SyncResult,
  CommitEntry,
  UseGitHubOpts,
  UseGitHubReturn,
} from "./use-github-types";
import { connectGitHub } from "@/lib/api";

const API_URL = process.env.NEXT_PUBLIC_API_URL ?? "http://localhost:4000";

// ─── Hook ───────────────────────────────────────────────────

export function useGitHub(opts: UseGitHubOpts): UseGitHubReturn {
  const { projectId, accessToken, apiBase = API_URL } = opts;

  const [status, setStatus] = useState<SyncStatus | null>(null);
  const [repos, setRepos] = useState<GitHubRepo[]>([]);
  const [reposLoading, setReposLoading] = useState(false);
  const [githubUsername, setGithubUsername] = useState<string | null>(null);
  const [isGitHubConnected, setIsGitHubConnected] = useState(false);
  const [pushing, setPushing] = useState(false);
  const [pulling, setPulling] = useState(false);
  const [connecting, setConnecting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [commits, setCommits] = useState<CommitEntry[]>([]);
  const [commitsLoading, setCommitsLoading] = useState(false);

  // Track the github token (from OAuth callback URL params or prop)
  const initialCheckDone = useRef(false);

  // ─── API helper ──────────────────────────────────────────

  const fetchJson = useCallback(
    async <T>(url: string, init?: RequestInit): Promise<T> => {
      const headers: Record<string, string> = {
        "Content-Type": "application/json",
        Authorization: `Bearer ${accessToken}`,
        ...((init?.headers as Record<string, string>) ?? {}),
      };


      const res = await fetch(`${apiBase}${url}`, {
        ...init,
        headers,
      });

      const json = await res.json();

      if (!res.ok) {
        throw new Error(json.message ?? json.error ?? `Request failed (${res.status})`);
      }

      return json.data as T;
    },
    [apiBase, accessToken]
  );

  // ─── Check user-level GitHub connection status ───────────

  useEffect(() => {
    if (initialCheckDone.current) return;
    initialCheckDone.current = true;

    (async () => {
      try {
        const data = await fetchJson<{
          connected: boolean;
          githubUsername: string | null;
          tokenExpired?: boolean;
        }>("/github/status");

        setIsGitHubConnected(data.connected);
        if (data.githubUsername) {
          setGithubUsername(data.githubUsername);
        }
      } catch {
        // Not connected or API unavailable
      }
    })();
  }, [fetchJson]);

  // ─── Refresh project sync status ─────────────────────────

  const refreshStatus = useCallback(async () => {
    try {
      const data = await fetchJson<SyncStatus>(
        `/projects/${projectId}/github/status`
      );
      setStatus(data);
      setError(null);
    } catch (err) {
      const message = err instanceof Error ? err.message : "Failed to get status";
      setError(message);
    }
  }, [fetchJson, projectId]);

  // Load project-level status on mount
  useEffect(() => {
    void refreshStatus();
  }, [refreshStatus]);

  // ─── Initiate OAuth ──────────────────────────────────────

  const initiateOAuth = useCallback(() => {
    connectGitHub(`/editor/${projectId}`).catch((err: unknown) => {
      setError(err instanceof Error ? err.message : "Failed to connect GitHub");
    });
  }, [projectId]);

  // ─── Load repos ──────────────────────────────────────────

  const loadRepos = useCallback(async () => {
    setReposLoading(true);
    try {
      const data = await fetchJson<GitHubRepo[]>("/github/repos");
      setRepos(data);
    } catch (err) {
      const message = err instanceof Error ? err.message : "Failed to load repos";
      setError(message);
    } finally {
      setReposLoading(false);
    }
  }, [fetchJson]);

  // ─── Connect project to repo ────────────────────────────

  const connect = useCallback(
    async (connectOpts: {
      repoOwner: string;
      repoName: string;
      branch: string;
      createNew: boolean;
      isPrivate: boolean;
      description: string;
    }) => {
      setConnecting(true);
      setError(null);

      try {
        await fetchJson(`/projects/${projectId}/github/connect`, {
          method: "POST",
          body: JSON.stringify({
            repoOwner: connectOpts.repoOwner,
            repoName: connectOpts.repoName,
            branch: connectOpts.branch,
            createNew: connectOpts.createNew,
            isPrivate: connectOpts.isPrivate,
            description: connectOpts.description,
          }),
        });

        await refreshStatus();
      } catch (err) {
        const message = err instanceof Error ? err.message : "Connection failed";
        await refreshStatus();
        setError(message);
        throw err;
      } finally {
        setConnecting(false);
      }
    },
    [fetchJson, projectId, refreshStatus]
  );

  // ─── Push ────────────────────────────────────────────────

  const push = useCallback(
    async (message: string, force = false): Promise<SyncResult> => {
      setPushing(true);
      setError(null);

      try {
        const result = await fetchJson<SyncResult>(
          `/projects/${projectId}/github/push`,
          {
            method: "POST",
            body: JSON.stringify({ message, force }),
          }
        );

        await refreshStatus();
        return result;
      } catch (err) {
        const errMessage = err instanceof Error ? err.message : "Push failed";
        await refreshStatus();
        setError(errMessage);
        throw err;
      } finally {
        setPushing(false);
      }
    },
    [fetchJson, projectId, refreshStatus]
  );

  // ─── Pull ────────────────────────────────────────────────

  const pull = useCallback(async (): Promise<SyncResult> => {
    setPulling(true);
    setError(null);

    try {
      const result = await fetchJson<SyncResult>(
        `/projects/${projectId}/github/pull`,
        {
          method: "POST",
        }
      );

      await refreshStatus();
      return result;
    } catch (err) {
      const errMessage = err instanceof Error ? err.message : "Pull failed";
      await refreshStatus();
      setError(errMessage);
      throw err;
    } finally {
      setPulling(false);
    }
  }, [fetchJson, projectId, refreshStatus]);

  // ─── Load commit history ─────────────────────────────────

  const loadCommits = useCallback(async () => {
    setCommitsLoading(true);
    try {
      const data = await fetchJson<{
        commits: CommitEntry[];
        total: number;
      }>(`/projects/${projectId}/github/commits`);
      setCommits(data.commits);
    } catch {
      // Silently fail
    } finally {
      setCommitsLoading(false);
    }
  }, [fetchJson, projectId]);

  // ─── Disconnect project ──────────────────────────────────

  const disconnect = useCallback(async () => {
    try {
      await fetchJson(`/projects/${projectId}/github/connect`, {
        method: "DELETE",
      });
      setStatus(null);
      setCommits([]);
      await refreshStatus();
    } catch (err) {
      const message = err instanceof Error ? err.message : "Disconnect failed";
      setError(message);
    }
  }, [fetchJson, projectId, refreshStatus]);

  // ─── Disconnect user-level GitHub ────────────────────────

  const disconnectUser = useCallback(async () => {
    try {
      await fetchJson("/github/disconnect", {
        method: "DELETE",
      });
      setIsGitHubConnected(false);
      setGithubUsername(null);
      setRepos([]);
    } catch (err) {
      const message = err instanceof Error ? err.message : "Disconnect failed";
      setError(message);
    }
  }, [fetchJson]);

  // ─── Clear error ──────────────────────────────────────────

  const clearError = useCallback(() => setError(null), []);

  return {
    status,
    isGitHubConnected,
    githubUsername,
    repos,
    reposLoading,
    pushing,
    pulling,
    connecting,
    error,
    commits,
    commitsLoading,
    initiateOAuth,
    connect,
    push,
    pull,
    refreshStatus,
    loadRepos,
    loadCommits,
    disconnect,
    disconnectUser,
    clearError,
  };
}
