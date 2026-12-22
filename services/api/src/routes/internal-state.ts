// What only this program knows, or can find out: how much it writes down about
// its work, what the services that it calls are doing, and how it keeps
// programs apart. rigo-api says who may ask.
import { Hono } from "hono";
import { getIntegration } from "../integrations/registry/index.js";
import { resolveAuth } from "../integrations/runner-helpers.js";
import { xray } from "../integrations/xray.js";
import type { ProfileKey } from "../sandbox/orchestrator.js";
import { resolveProfile } from "../sandbox/profile-resolver.js";
import { getGlobalLevel, refreshOverrideCaches, setGlobalLevel } from "../tracing/level-registry.js";
import type { TracingLevel } from "../tracing/types.js";
import { getSandboxRegistry } from "../../../../packages/dovault/src/sandbox-registry.js";

export const internalStateRoutes = new Hono({ strict: false });

internalStateRoutes.post("/tracing", async (c) => {
  const asked = await c.req.json<{ do: string; level?: TracingLevel; pattern?: string }>();
  if (asked.do === "pattern") {
    try {
      new RegExp(asked.pattern ?? "");
      return c.json({ valid: true });
    } catch {
      return c.json({ valid: false });
    }
  }
  if (asked.do === "refresh") {
    await refreshOverrideCaches();
    return c.json({});
  }
  // The level until now, also when it gets another one.
  return c.json({ level: asked.level ? setGlobalLevel(asked.level) : getGlobalLevel() });
});

internalStateRoutes.post("/xray", async (c) => {
  const asked = await c.req.json<{ what: string; id: string; limit: number; name?: string; source?: "docore" | "dovault" }>();
  const { id, limit, name, source } = asked;
  const answers: Record<string, () => unknown> = {
    active: () => xray.getActive(),
    stuck: () => xray.getStuck(limit),
    "all-stats": () => xray.getAllStats(),
    stats: () => xray.getStats(id),
    history: () => xray.getHistory(id, limit),
    call: () => xray.getCall(id),
    spans: () => xray.getSpans({ source: source ?? undefined, name: name ?? undefined, limit }),
    "span-stats": () => xray.getSpanStats(),
  };
  return c.json({ found: answers[asked.what]?.() ?? null });
});

internalStateRoutes.post("/sandbox", async (c) => {
  const asked = await c.req.json<{ workspace?: string; user: string; profile: string }>();
  if (!asked.workspace) return c.json(await getSandboxRegistry().probeAll());
  const profile = await resolveProfile(asked.profile as ProfileKey, {
    projectId: "_preview",
    workspaceId: asked.workspace,
    userId: asked.user,
    sessionId: "_preview",
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    hardening: (process.env.DOABLE_HARDENING_LEVEL as any) ?? "dev",
  });
  return c.json(profile);
});

// Whether the code of a service finds that a key works, if it can tell.
internalStateRoutes.post("/validate", async (c) => {
  const { integration, credentials } = await c.req.json<{ integration: string; credentials: unknown }>();
  const known = getIntegration(integration);
  if (!known) return c.json({});
  try {
    const code = await import(known.piecePackage);
    const first = Object.keys(code)[0];
    const piece = code.default ?? (first ? code[first] : undefined);
    const result = await piece?.auth?.validate?.({ auth: resolveAuth(known.authType, credentials) });
    return c.json({ valid: result?.valid, error: result?.error });
  } catch {
    return c.json({});
  }
});
