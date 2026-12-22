/**
 * What only this program knows about running turns: ai-status, traces/live,
 * stream-resume, abort, answers to questions.
 */
import { Hono } from "hono";
import { streamSSE } from "hono/streaming";
import { sql } from "../../db/index.js";
import { getCopilotManager } from "../../ai/providers/copilot-manager.js";
import { getActiveTrace } from "../../ai/trace-collector.js";
import { authMiddleware, type AuthEnv } from "../../middleware/auth.js";
import { projectSessions, activeRequests } from "./session-state.js";
import { readStreamBuffer } from "./stream-buffer.js";
import { resolveUserInput } from "./user-input-registry.js";

export function registerMiscRoutes(app: Hono<AuthEnv>) {
  // ─── POST /projects/:id/chat/user-input ──
  // Answer a blocking "ask the user" prompt raised by a tool mid-turn (e.g.
  // the NotebookLM duplicate-notebook / infographic-reuse forks). Resolves the
  // paused tool handler so the SAME streaming turn continues — this is NOT a
  // new chat message. authMiddleware for /projects/:id/chat/* is applied in
  // the chat index router.
  app.post("/projects/:id/chat/user-input", async (c) => {
    const projectId = c.req.param("id");
    let body: { requestId?: string; value?: string; freeform?: boolean };
    try {
      body = await c.req.json();
    } catch {
      return c.json({ ok: false, error: "invalid JSON body" }, 400);
    }
    const requestId = typeof body.requestId === "string" ? body.requestId : "";
    const value = typeof body.value === "string" ? body.value : "";
    const freeform = body.freeform === true;
    if (!requestId) return c.json({ ok: false, error: "requestId required" }, 400);
    const accepted = resolveUserInput(requestId, value, freeform, projectId);
    // 409 (not 404) so the client can distinguish "already answered / expired"
    // from a bad route, and show a gentle "this prompt is no longer active".
    if (!accepted) return c.json({ ok: false, error: "no matching pending request" }, 409);
    return c.json({ ok: true });
  });

  // ─── GET /projects/:id/ai-status ──
  app.use("/projects/:id/ai-status", authMiddleware);
  app.get("/projects/:id/ai-status", async (c) => {
    const projectId = c.req.param("id");
    const active = activeRequests.get(projectId);
    if (active) {
      return c.json({ active: true, mode: active.mode, startedAt: active.startedAt, elapsed: Date.now() - active.startedAt });
    }
    return c.json({ active: false });
  });

  // ─── GET /projects/:id/traces/live ──
  app.use("/projects/:id/traces/live", authMiddleware);
  app.get("/projects/:id/traces/live", async (c) => {
    const projectId = c.req.param("id");
    const active = getActiveTrace(projectId);
    if (active) {
      return c.json({ active: true, events: active.getEvents(), summary: active.getSummary() });
    }
    try {
      const [row] = await sql`
        SELECT id, events, status, duration_ms, tool_call_count, auto_continue_count,
               thinking_chars, response_chars, turn_started_at, turn_ended_at, error_message
        FROM chat_traces WHERE project_id = ${projectId}
        ORDER BY created_at DESC LIMIT 1
      `;
      if (row) return c.json({ active: false, trace: row });
    } catch { /* non-critical */ }
    return c.json({ active: false, trace: null });
  });

  // ─── GET /projects/:id/chat/stream-resume ──
  // Replay buffered SSE events for an in-flight generation after a client
  // refresh/disconnect. Does NOT affect backend generation (which runs
  // detached from the HTTP request). Returns monotonically-numbered events
  // with `seq > lastSeq`, then a terminal `complete` once generation ends.
  //
  // Query params:
  //   - messageId (required): ephemeral messageId from /chat/status
  //   - lastSeq (optional, default 0): highest seq already seen by client
  //
  // Terminal events (exactly one):
  //   - {type: "complete"}        — buffer marked done
  //   - {type: "already_complete"} — no buffer, but a saved message exists
  //                                  (client should fall back to /chat/history)
  //   - {type: "no_buffer"}        — no buffer and no saved message
  app.get("/projects/:id/chat/stream-resume", async (c) => {
    const projectId = c.req.param("id");
    const messageId = c.req.query("messageId");
    const lastSeqRaw = c.req.query("lastSeq");
    const lastSeq = Math.max(0, parseInt(lastSeqRaw ?? "0", 10) || 0);

    if (!messageId) {
      return c.json({ error: "messageId query param required" }, 400);
    }

    c.header("X-Accel-Buffering", "no");

    return streamSSE(c, async (stream) => {
      let cursor = lastSeq;
      let clientGone = false;
      c.req.raw.signal.addEventListener("abort", () => { clientGone = true; });

      // Safety cap — keep the loop from running indefinitely if something
      // upstream forgets to mark the buffer done.
      const MAX_WALL_MS = 10 * 60_000; // 10 min (matches ACTIVE_TTL_MS)
      const startedAt = Date.now();

      while (!clientGone) {
        if (Date.now() - startedAt > MAX_WALL_MS) {
          try {
            await stream.writeSSE({ data: JSON.stringify({ type: "resume_timeout" }) });
          } catch { /* ignore */ }
          return;
        }

        const buf = await readStreamBuffer(messageId);

        if (!buf) {
          // Buffer missing — decide between three cases.
          // messageId here is the ephemeral stream id (NOT ai_messages.id), so
          // we check ai_active_streams to distinguish "still starting" from
          // "already completed".
          try {
            const [active] = await sql`
              SELECT message_id FROM ai_active_streams
              WHERE project_id = ${projectId} AND message_id = ${messageId}
              LIMIT 1
            `;
            if (active) {
              // Stream is registered but buffer not yet populated (race on
              // first event) — wait briefly and retry.
              await new Promise((r) => setTimeout(r, 150));
              continue;
            }
            // Not actively streaming — either the message was finalized (common
            // case) or the stream is unknown. In both cases client should
            // fall back to /chat/history to pick up the persisted message.
            await stream.writeSSE({ data: JSON.stringify({ type: "already_complete" }) });
          } catch {
            await stream.writeSSE({ data: JSON.stringify({ type: "no_buffer" }) });
          }
          return;
        }

        // Replay any new events with seq > cursor.
        for (const evt of buf.events) {
          if (evt.seq <= cursor) continue;
          try {
            await stream.writeSSE({
              data: JSON.stringify({ type: evt.type, data: evt.data, seq: evt.seq }),
            });
          } catch {
            clientGone = true;
            break;
          }
          cursor = evt.seq;
        }
        if (clientGone) return;

        if (buf.done) {
          try {
            const terminal: { type: string; error?: string } = { type: "complete" };
            if (buf.error) terminal.error = buf.error;
            await stream.writeSSE({ data: JSON.stringify(terminal) });
          } catch { /* ignore */ }
          return;
        }

        // Still generating — wait a tick and re-poll.
        await new Promise((r) => setTimeout(r, 150));
      }
    });
  });

  // ─── POST /projects/:id/chat/abort ──
  app.post("/projects/:id/chat/abort", async (c) => {
    const projectId = c.req.param("id");
    const sessionId = projectSessions.get(projectId) ?? projectSessions.get(`${projectId}:visual-edit`);
    if (sessionId) {
      const engine = getCopilotManager().tryGetEngine(projectId);
      if (engine) {
        try { await engine.abortSession(sessionId); } catch { /* Ignore */ }
      }
    }
    return c.json({ data: { aborted: true } });
  });

}
