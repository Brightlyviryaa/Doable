// Runs a command that the AI wants, kept apart from everything else.
import { jailedSpawn, type SpawnContext } from "../../sandbox/orchestrator.js";
import { acquireDevUid } from "../../runtime/dev-uid-allocator.js";

const MAX_OUTPUT_BYTES = 1_000_000; // 1 MB cap per stream, per PRD §6.4 / §8.

function truncateOutput(s: string): string {
  if (Buffer.byteLength(s, "utf8") <= MAX_OUTPUT_BYTES) return s;
  // Slice on bytes — JS strings are UTF-16, but Copilot transcript expects
  // UTF-8 sizes. Buffer slice keeps the cap honest at the wire level.
  const buf = Buffer.from(s, "utf8").slice(0, MAX_OUTPUT_BYTES);
  return buf.toString("utf8") + "\n[truncated: output exceeded 1 MB]";
}

export async function runBash(
  ctx: { project: string; workspace: string | null; user: string },
  command: string,
) {
  const projectSandboxUid = acquireDevUid(ctx.project) ?? undefined;

  const spawnCtx: SpawnContext = {
    projectId: ctx.project,
    workspaceId: ctx.workspace,
    userId: ctx.user,
    sessionId: ctx.project,
    hardening:
      (process.env.DOABLE_HARDENING_LEVEL as SpawnContext["hardening"]) ??
      "dev",
    hostUid: projectSandboxUid,
  };

  try {
    const result = await jailedSpawn(
      "/bin/sh",
      ["-c", command],
      spawnCtx,
      "ai-bash",
    );

    const stdout = truncateOutput(result.stdout);
    const stderr = truncateOutput(result.stderr);
    const success = result.exitCode === 0 && !result.oomKilled;

    const output = [
      stdout,
      stderr ? `\n[stderr]\n${stderr}` : "",
    ].join("");

    return {
      success,
      output,
      exitCode: result.exitCode,
      durationMs: result.durationMs,
      oomKilled: result.oomKilled,
      backendId: result.backendId,
      profileId: result.profileId,
      message: success
        ? `Command exited 0 in ${result.durationMs}ms (backend=${result.backendId})`
        : result.oomKilled
          ? `Command killed (OOM) after ${result.durationMs}ms`
          : `Command exited ${result.exitCode} in ${result.durationMs}ms`,
    };
  } catch (err) {
    const message = err instanceof Error ? err.message : String(err);
    return {
      success: false,
      output: "",
      error: `bash: sandbox spawn failed — ${message}`,
    };
  }
}
