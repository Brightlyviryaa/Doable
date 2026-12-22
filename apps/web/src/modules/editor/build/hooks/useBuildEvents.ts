import { useEffect } from "react";

import { getStoredTokens } from "@/lib/api";

import { useBuildStore } from "../store/build-store";

const API_URL = process.env.NEXT_PUBLIC_API_URL ?? "http://localhost:4000";

const RECONNECT_DELAY_MS = 1500;

export function useBuildEvents(projectId: string | null | undefined): void {
  useEffect(() => {
    if (!projectId) return;

    const store = useBuildStore.getState();
    store.reset(projectId);

    let request: AbortController | null = null;
    let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
    let cancelled = false;

    const ingest = (line: string) => {
      if (!line.startsWith("data:")) return;
      try {
        const parsed = JSON.parse(line.slice(5)) as {
          type?: string;
          data?: unknown;
          seq?: number;
          ts?: number;
        };
        if (typeof parsed.type !== "string") return;
        useBuildStore.getState().ingest({
          type: parsed.type,
          data: parsed.data,
          seq: typeof parsed.seq === "number" ? parsed.seq : 0,
          ts: typeof parsed.ts === "number" ? parsed.ts : Date.now(),
        });
      } catch {
        // ignore malformed payloads
      }
    };

    // Not an EventSource, as that cannot say who is asking.
    const connect = async () => {
      request = new AbortController();
      try {
        const { accessToken } = getStoredTokens();
        const response = await fetch(
          `${API_URL}/projects/${encodeURIComponent(projectId)}/build/stream?cursor=latest`,
          {
            headers: accessToken ? { Authorization: `Bearer ${accessToken}` } : {},
            signal: request.signal,
          },
        );
        if (response.ok && response.body) {
          useBuildStore.getState().setStatus("running");
          const reader = response.body.pipeThrough(new TextDecoderStream()).getReader();
          let rest = "";
          for (;;) {
            const { done, value } = await reader.read();
            if (done) break;
            const lines = (rest + value).split("\n");
            rest = lines.pop() ?? "";
            lines.forEach(ingest);
          }
        }
      } catch {
        // tried again below
      }
      if (cancelled) return;
      useBuildStore.getState().setStatus("disconnected");
      scheduleReconnect();
    };

    const scheduleReconnect = () => {
      if (cancelled || reconnectTimer) return;
      reconnectTimer = setTimeout(() => {
        reconnectTimer = null;
        void connect();
      }, RECONNECT_DELAY_MS);
    };

    void connect();

    return () => {
      cancelled = true;
      if (reconnectTimer) {
        clearTimeout(reconnectTimer);
        reconnectTimer = null;
      }
      request?.abort();
    };
  }, [projectId]);
}
