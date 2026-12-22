// Tells rigo-api what the server of a project says: one event per line.
import { getOrCreateBuffer, subscribe } from "./index.js";
import type { BuildEvent } from "./types.js";

/** What a slow reader may miss before it is cut off, in characters. */
const MAX_WAITING = 4 * 1024 * 1024;

export function relayEvents(project: string, after: number | null): Response {
  const encoder = new TextEncoder();
  let stop = (): void => {};
  const body = new ReadableStream<Uint8Array>(
    {
      start(controller) {
        const tell = (e: BuildEvent): void => {
          if ((controller.desiredSize ?? 0) <= 0) {
            stop();
            controller.close();
            return;
          }
          const line = { type: e.type, data: (e as { data?: unknown }).data, seq: e.seq, ts: e.ts };
          controller.enqueue(encoder.encode(JSON.stringify(line) + "\n"));
        };
        if (after !== null) {
          const past = getOrCreateBuffer(project).events.toArray().filter((e) => e.seq > after);
          const lines = past.map((e) => JSON.stringify({ type: e.type, data: (e as { data?: unknown }).data, seq: e.seq, ts: e.ts }) + "\n");
          if (lines.length > 0) controller.enqueue(encoder.encode(lines.join("")));
        }
        stop = subscribe(project, tell);
      },
      cancel() {
        stop();
      },
    },
    { highWaterMark: MAX_WAITING, size: (part) => part?.byteLength ?? 1 },
  );
  return new Response(body, { headers: { "content-type": "application/x-ndjson" } });
}
