"use client";

import { useEffect, useRef, useState } from "react";
import { Loader2 } from "lucide-react";
import { apiFetch } from "@/lib/api";

/** Tells the window that opened this one. */
function tell(result: { success: boolean; error?: string; connectorName?: string }) {
  try {
    window.opener?.postMessage({ type: "doable:mcp-oauth-complete", ...result }, window.location.origin);
  } catch { /* the opener may be gone */ }
}

/**
 * Where an MCP server comes back to, in a popup, after someone allowed access.
 * The API checks that it is who asked for it.
 */
export default function ServerConnectedPage() {
  const started = useRef(false);
  const [error, setError] = useState<string | null>(null);
  const [connected, setConnected] = useState<string | null>(null);

  useEffect(() => {
    if (started.current) return;
    started.current = true;
    const params = new URLSearchParams(window.location.hash.slice(1));
    window.history.replaceState(null, "", window.location.pathname);
    const fail = (reason: string) => {
      setError(reason);
      tell({ success: false, error: reason });
    };
    const refused = params.get("error");
    if (refused) {
      fail(refused);
      return;
    }
    apiFetch<{ data: { connectorName: string } }>("/connectors/mcp-oauth/finish", {
      method: "POST",
      body: JSON.stringify({ code: params.get("code") ?? "", state: params.get("state") ?? "" }),
    })
      .then(({ data }) => {
        setConnected(data.connectorName);
        tell({ success: true, connectorName: data.connectorName });
        setTimeout(() => window.close(), 1000);
      })
      .catch((err: unknown) => fail(err instanceof Error ? err.message : "Connection failed"));
  }, []);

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
      ) : (
        <>
          <Loader2 className="h-8 w-8 animate-spin text-brand-400" />
          <p className="text-zinc-300">Connecting...</p>
        </>
      )}
    </div>
  );
}
