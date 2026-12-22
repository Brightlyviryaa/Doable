// What a turn of the AI needs that rigo-api does not have: its tools. rigo-api
// runs the turn. It keeps the answer of
// `/open` open for that long; when it hangs up, the turn is forgotten here.
import { randomUUID } from "node:crypto";
import type { Tool } from "../ai/tools/define.js";
import { Hono } from "hono";
import { stream } from "hono/streaming";
import { buildAutoFixPrompt, detectPreviewError } from "../ai/preview-errors.js";
import { createAllTools } from "../ai/providers/copilot-tool-loader.js";
import { registerActiveTrace, removeActiveTrace } from "../ai/trace-infra.js";
import { ensureMcpCacheFresh } from "../mcp/cache-warmer.js";
import { collectUiResources } from "../mcp/tool-bridge.js";
import { cancelUserInputsForProject, registerUserInputEmitter, resolveUserInput } from "./chat/user-input-registry.js";

interface Opened {
  project: string;
  workspace: string;
  user: string;
}

/** The tools of the turns that run now. */
const turns = new Map<string, Map<string, Tool>>();

export const internalTurnRoutes = new Hono({ strict: false });

internalTurnRoutes.post("/open", async (c) => {
  const { project, workspace, user } = await c.req.json<Opened>();
  return stream(c, async (lines) => {
    const say = (value: unknown) => void lines.write(`${JSON.stringify(value)}\n`).catch(() => {});
    const gone = new Promise<void>((resolve) => lines.onAbort(resolve));
    const id = randomUUID();
    const trace = { pushRaw: (type: string, data: unknown) => say({ trace: { type, data } }) };
    const forget = registerUserInputEmitter(project, (question) => say({ question }));
    registerActiveTrace(project, trace);
    try {
      // So that rigo-api can tell the AI what the servers do.
      await ensureMcpCacheFresh(workspace);
      const tools = await createAllTools(project, workspace, user);
      turns.set(id, new Map(tools.map((tool) => [tool.name, tool])));
      say({ turn: id, tools: tools.map(({ name, description, parameters }) => ({ name, description, parameters })) });
      if (!lines.aborted) await gone;
    } catch (error) {
      say({ error: error instanceof Error ? error.message : String(error) });
    } finally {
      turns.delete(id);
      forget();
      removeActiveTrace(project);
      cancelUserInputsForProject(project);
    }
  });
});

internalTurnRoutes.post("/call", async (c) => {
  const asked = await c.req.json<{ turn: string; tool: string; arguments: unknown; id: string; session: string }>();
  const tool = turns.get(asked.turn)?.get(asked.tool);
  if (!tool?.handler) return c.json({ error: `Tool '${asked.tool}' does not exist` }, 404);
  const { handler } = tool;
  const call = { sessionId: asked.session, toolCallId: asked.id, toolName: asked.tool, arguments: asked.arguments };
  const [result, resources] = await collectUiResources(async () => handler(asked.arguments, call));
  return c.json({ result: result ?? null, resources });
});

// The answer to a question of a tool.
internalTurnRoutes.post("/answer", async (c) => {
  const { project, request, value, freeform } = await c.req.json<{
    project: string;
    request: string;
    value: string;
    freeform: boolean;
  }>();
  return c.json({ found: resolveUserInput(request, value, freeform, project) });
});

// Whether the preview shows an error, and what to tell the AI about it.
internalTurnRoutes.post("/check", async (c) => {
  const { project } = await c.req.json<{ project: string }>();
  const found = await detectPreviewError(project);
  return c.json(found ? { error: found.message, prompt: buildAutoFixPrompt(found.message) } : {});
});
