// ─── Commit Operations ───────────────────────────────────────
import { execGit } from "./exec.js";

export interface GitAuthor {
  name: string;
  email: string;
}

export interface CommitOpts {
  author?: GitAuthor;
  type?: "ai" | "user" | "sync" | "restore" | "migration" | "init";
  sessionMessageId?: string;
}

export interface GitCommitInfo {
  sha: string;
  shortSha: string;
  message: string;
  author: GitAuthor;
  timestamp: string;
}

const DEFAULT_AUTHOR: GitAuthor = {
  name: "Doable",
  email: "noreply@doable.me",
};

export async function autoCommit(
  projectPath: string,
  message: string,
  opts?: CommitOpts
): Promise<GitCommitInfo | null> {
  await execGit(projectPath, ["add", "-A"]);

  // Check if there are staged changes
  try {
    await execGit(projectPath, ["diff", "--cached", "--quiet"]);
    // If diff --cached --quiet succeeds (exit 0), working tree is clean
    return null;
  } catch {
    // Non-zero exit means there are staged changes — continue
  }

  const author = opts?.author ?? DEFAULT_AUTHOR;
  const trailers: string[] = [];
  if (opts?.type) trailers.push(`Doable-Type: ${opts.type}`);
  if (opts?.sessionMessageId)
    trailers.push(`Doable-Session: ${opts.sessionMessageId}`);

  const fullMessage =
    trailers.length > 0
      ? `${message}\n\n${trailers.join("\n")}`
      : message;

  await execGit(projectPath, [
    "commit",
    "-m",
    fullMessage,
    `--author=${author.name} <${author.email}>`,
  ]);

  const { stdout } = await execGit(projectPath, [
    "log",
    "-1",
    "--format=%H%n%h%n%an%n%ae%n%aI%n%s",
  ]);
  const parts = stdout.split("\n");

  return {
    sha: parts[0] ?? "",
    shortSha: parts[1] ?? "",
    message: parts[5] ?? "",
    author: { name: parts[2] ?? "", email: parts[3] ?? "" },
    timestamp: parts[4] ?? "",
  };
}
