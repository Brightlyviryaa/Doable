"use client";

import { useCallback, useEffect, useRef, useState } from "react";
import { Loader2 } from "lucide-react";
import { chooseForIntegration, finishConnectingIntegration, type ConnectedIntegration } from "@/lib/api";

/** Tells the window that opened this one, and closes it. */
function done({ integrationId, displayName }: ConnectedIntegration) {
  const result = { type: "doable:enhanced-auth-complete", integrationId, displayName, status: "success" };
  try {
    window.opener?.postMessage(result, window.location.origin);
  } catch { /* the opener may be gone */ }
  try {
    localStorage.setItem("doable_enhanced_auth_complete", JSON.stringify({ ...result, at: Date.now() }));
  } catch { /* storage may be blocked */ }
  setTimeout(() => window.close(), 500);
}

/**
 * Where a service comes back to, in a popup, after someone allowed access. The
 * API checks that it is who asked for it.
 */
export default function IntegrationConnectedPage() {
  const started = useRef(false);
  const [error, setError] = useState<string | null>(null);
  const [choice, setChoice] = useState<ConnectedIntegration | null>(null);
  const [connected, setConnected] = useState<string | null>(null);

  const handle = useCallback((step: Promise<ConnectedIntegration>) => {
    step
      .then((result) => {
        if (result.resources?.length) {
          setChoice(result);
          return;
        }
        setConnected(result.displayName);
        done(result);
      })
      .catch((err: unknown) => {
        setError(err instanceof Error ? err.message : "Connection failed");
      });
  }, []);

  useEffect(() => {
    if (started.current) return;
    started.current = true;
    const params = new URLSearchParams(window.location.hash.slice(1));
    window.history.replaceState(null, "", window.location.pathname);
    const refused = params.get("error");
    if (refused) {
      setError(refused);
      return;
    }
    handle(finishConnectingIntegration(params.get("code") ?? "", params.get("state") ?? ""));
  }, [handle]);

  const choose = (resourceId: string) => {
    const session = choice?.session ?? "";
    setChoice(null);
    handle(chooseForIntegration(session, resourceId));
  };

  return (
    <div className="flex min-h-screen flex-col items-center justify-center gap-4 p-6">
      {error ? (
        <>
          <p className="text-center text-red-400">Connection failed: {error}</p>
          <button type="button" onClick={() => window.close()} className="text-sm underline">
            Close this window
          </button>
        </>
      ) : connected ? (
        <p className="text-zinc-300">Connected {connected}. This window will close automatically.</p>
      ) : choice ? (
        <div className="w-full max-w-md">
          <h1 className="mb-4 text-lg font-semibold">{choice.label ?? "Select a resource"}</h1>
          <ul className="space-y-2">
            {choice.resources?.map((resource) => (
              <li key={resource.id}>
                <button
                  type="button"
                  onClick={() => choose(resource.id)}
                  className="w-full rounded-lg border border-zinc-700 px-4 py-3 text-left text-sm hover:border-brand-400"
                >
                  <strong>{resource.name}</strong>
                  {resource.description && <span className="block text-zinc-500">{resource.description}</span>}
                </button>
              </li>
            ))}
          </ul>
        </div>
      ) : (
        <>
          <Loader2 className="h-8 w-8 animate-spin text-brand-400" />
          <p className="text-zinc-300">Connecting...</p>
        </>
      )}
    </div>
  );
}
