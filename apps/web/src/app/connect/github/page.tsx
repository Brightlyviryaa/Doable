"use client";

import { useEffect, useRef, useState } from "react";
import { Loader2 } from "lucide-react";
import { finishConnectingGitHub } from "@/lib/api";

/**
 * Where GitHub comes back to after someone allowed access to their
 * repositories. The API checks that it is who asked for it.
 */
export default function GitHubConnectedPage() {
  const started = useRef(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (started.current) return;
    started.current = true;
    const params = new URLSearchParams(window.location.hash.slice(1));
    window.history.replaceState(null, "", window.location.pathname);
    finishConnectingGitHub(params.get("code") ?? "", params.get("state") ?? "")
      .then(({ returnTo }) => window.location.replace(returnTo))
      .catch((err: unknown) => {
        setError(err instanceof Error ? err.message : "Failed to connect GitHub");
      });
  }, []);

  return (
    <div className="flex min-h-screen flex-col items-center justify-center gap-4">
      {error ? (
        <>
          <p className="text-red-400">{error}</p>
          <a href="/dashboard" className="text-sm underline">
            Back to the dashboard
          </a>
        </>
      ) : (
        <>
          <Loader2 className="h-8 w-8 animate-spin text-brand-400" />
          <p className="text-zinc-300">Connecting your GitHub account...</p>
        </>
      )}
    </div>
  );
}
