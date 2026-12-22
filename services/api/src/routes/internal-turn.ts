// What a turn of the AI needs that rigo-api does not have: what the AI is told
// about a project, and its tools. rigo-api runs the turn. It keeps the answer of
// `/open` open for that long; when it hangs up, the turn is forgotten here.
import { randomUUID } from "node:crypto";
import { rm } from "node:fs/promises";
import type { Tool } from "../ai/tools/define.js";
import { Hono } from "hono";
import { stream } from "hono/streaming";
import { processAttachments, type RawAttachment } from "../ai/attachments.js";
import { buildProjectContextForMode, parseSkillInvocations } from "../ai/context-builder.js";
import { buildAutoFixPrompt, detectPreviewError } from "../ai/preview-errors.js";
import { createAllTools } from "../ai/providers/copilot-tool-loader.js";
import { materializeSkillsForSession } from "../ai/skills-materializer.js";
import { registerActiveTrace, removeActiveTrace } from "../ai/trace-infra.js";
import { modeToolQueries } from "@doable/db";
import { sql } from "../db/index.js";
import { collectUiResources } from "../mcp/tool-bridge.js";
import { buildSystemPrompt } from "./chat/system-prompts.js";
import { cancelUserInputsForProject, registerUserInputEmitter, resolveUserInput } from "./chat/user-input-registry.js";

type Mode = "agent" | "plan" | "chat" | "visual-edit";

interface Opened {
  project: string;
  workspace: string;
  user: string;
  mode: Mode;
  content: string;
  attachments: RawAttachment[];
}

/** The tools of the turns that run now. */
const turns = new Map<string, Map<string, Tool>>();

const PLANNING = ["read_file", "list_files", "search_files", "ask_clarification", "create_plan", "mark_step_complete"];
const ONLY_PLANNING = ["ask_clarification", "create_plan", "mark_step_complete"];

async function toolsFor(all: Tool[], mode: Mode): Promise<Tool[]> {
  const modes = await modeToolQueries(sql)
    .list()
    .catch(() => []);
  const chosen = modes.find((one) => one.mode === mode);
  if (chosen) return all.filter((tool) => chosen.allowed_tools.includes(tool.name));
  return all.filter((tool) => (mode === "plan" ? PLANNING.includes(tool.name) : !ONLY_PLANNING.includes(tool.name)));
}

async function prepare(asked: Opened) {
  const { project, workspace, user, mode, content, attachments } = asked;
  const processed = attachments.length > 0 ? await processAttachments(attachments, content) : null;
  const { invokedSkillNames, cleanMessage } = parseSkillInvocations(content);
  let prompt = processed?.augmentedPrompt ?? content;
  if (invokedSkillNames.length > 0) prompt = cleanMessage + prompt.slice(content.length);
  const [context, all, skills] = await Promise.all([
    buildProjectContextForMode(project, mode, workspace, user, { invokedSkillNames, userMessage: content }),
    createAllTools(project, workspace, user),
    materializeSkillsForSession({ workspaceId: workspace, projectId: project, userId: user }).catch((error) => {
      console.warn(`[Turn] no skills for ${project}:`, error);
      return null;
    }),
  ]);
  return {
    prompt,
    files: processed?.fileAttachments ?? [],
    rules: await buildSystemPrompt(mode, project, context),
    context: context.length,
    skills: skills?.skillDirectories ?? [],
    tools: await toolsFor(all, mode),
    all: all.length,
  };
}

export const internalTurnRoutes = new Hono({ strict: false });

internalTurnRoutes.post("/open", async (c) => {
  const asked = await c.req.json<Opened>();
  const { project } = asked;
  return stream(c, async (lines) => {
    const say = (value: unknown) => void lines.write(`${JSON.stringify(value)}\n`).catch(() => {});
    const gone = new Promise<void>((resolve) => lines.onAbort(resolve));
    const id = randomUUID();
    const trace = { pushRaw: (type: string, data: unknown) => say({ trace: { type, data } }) };
    const forget = registerUserInputEmitter(project, (question) => say({ question }));
    registerActiveTrace(project, trace);
    let files: { path: string }[] = [];
    try {
      const ready = await prepare(asked);
      files = ready.files;
      turns.set(id, new Map(ready.tools.map((tool) => [tool.name, tool])));
      const tools = ready.tools.map(({ name, description, parameters }) => ({ name, description, parameters }));
      say({ ...ready, turn: id, tools });
      if (!lines.aborted) await gone;
    } catch (error) {
      say({ error: error instanceof Error ? error.message : String(error) });
    } finally {
      turns.delete(id);
      forget();
      removeActiveTrace(project);
      cancelUserInputsForProject(project);
      // They were only made for this turn.
      await Promise.all(files.map(({ path }) => rm(path, { force: true }).catch(() => {})));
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
