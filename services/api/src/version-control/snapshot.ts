import { readdir, readFile, stat } from "node:fs/promises";
import { join, relative } from "node:path";

// ─── Types ──────────────────────────────────────────────────
export interface FileEntry {
  path: string;
  content: string;
  size: number;
}

export interface Snapshot {
  files: FileEntry[];
  createdAt: string;
  totalSize: number;
}

// Directories and patterns to skip when snapshotting
const IGNORED_DIRS = new Set([
  "node_modules",
  ".git",
  "dist",
  ".next",
  ".turbo",
  ".cache",
  "__pycache__",
  ".env",
]);

const IGNORED_EXTENSIONS = new Set([
  ".lock",
  ".png",
  ".jpg",
  ".jpeg",
  ".gif",
  ".ico",
  ".woff",
  ".woff2",
  ".ttf",
  ".eot",
  ".mp4",
  ".webm",
  ".mp3",
  ".zip",
  ".tar",
  ".gz",
]);

const MAX_FILE_SIZE = 1024 * 1024; // 1 MB per file

// ─── Snapshot Creation ──────────────────────────────────────

async function collectFiles(
  basePath: string,
  currentPath: string,
  files: FileEntry[]
): Promise<void> {
  const entries = await readdir(currentPath, { withFileTypes: true });

  for (const entry of entries) {
    const fullPath = join(currentPath, entry.name);

    if (entry.isDirectory()) {
      if (IGNORED_DIRS.has(entry.name) || entry.name.startsWith(".")) {
        continue;
      }
      await collectFiles(basePath, fullPath, files);
    } else if (entry.isFile()) {
      const ext = entry.name.substring(entry.name.lastIndexOf(".")).toLowerCase();
      if (IGNORED_EXTENSIONS.has(ext)) continue;
      // Secrets: rigo-api leaves them out of snapshots as well.
      if (entry.name.startsWith(".env") && !entry.name.endsWith(".example")) continue;

      const fileStat = await stat(fullPath);
      if (fileStat.size > MAX_FILE_SIZE) continue;

      try {
        const content = await readFile(fullPath, "utf-8");
        const relativePath = relative(basePath, fullPath).replace(/\\/g, "/");
        files.push({
          path: relativePath,
          content,
          size: fileStat.size,
        });
      } catch {
        // Skip files that can't be read (binary, permission issues)
      }
    }
  }
}

export async function createSnapshot(projectPath: string): Promise<Snapshot> {
  const files: FileEntry[] = [];
  await collectFiles(projectPath, projectPath, files);

  const totalSize = files.reduce((sum, f) => sum + f.size, 0);

  return {
    files,
    createdAt: new Date().toISOString(),
    totalSize,
  };
}

// ─── Snapshot Serialization ─────────────────────────────────

export function snapshotToJson(snapshot: Snapshot): Record<string, unknown> {
  return {
    files: snapshot.files.map((f) => ({
      path: f.path,
      content: f.content,
      size: f.size,
    })),
    createdAt: snapshot.createdAt,
    totalSize: snapshot.totalSize,
  };
}
