// Files that the AI made in a chat. crates/rigo-api serves them at /artifacts
// and removes them after a day.
import { randomUUID } from "node:crypto";
import { mkdirSync, writeFileSync } from "node:fs";
import path from "node:path";

const FOLDER = path.join(process.env.DATA_DIR ?? path.join(process.cwd(), "data"), "artifacts");

/** Keeps a file and says what it is called in its address. */
export function storeArtifact(bytes: Buffer, fileName: string): string {
  mkdirSync(FOLDER, { recursive: true });
  const name = `${randomUUID()}-${fileName.replace(/[^A-Za-z0-9._-]/g, "_").replace(/^\.+/, "")}`;
  writeFileSync(path.join(FOLDER, name), bytes);
  return name;
}
