import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

// crates/rigo-api serves the templates. This reads their files for the parts
// of the API that make projects and are not ported yet.

const ROOT = findRoot();

function findRoot(): string {
  // From src/templates, or from wherever the build puts it in dist.
  let folder = fileURLToPath(new URL(".", import.meta.url));
  for (;;) {
    const root = join(folder, "templates");
    if (existsSync(join(root, "index.json"))) return root;
    const parent = join(folder, "..");
    if (parent === folder) throw new Error("services/api/templates is missing");
    folder = parent;
  }
}

interface Entry {
  id: string;
  framework_id: string;
  base?: string;
}

const entries = JSON.parse(readFileSync(join(ROOT, "index.json"), "utf-8")) as Entry[];

function addFiles(id: string, files: Record<string, string>): void {
  const root = join(ROOT, id, "files");
  for (const entry of readdirSync(root, { recursive: true, withFileTypes: true })) {
    if (!entry.isFile()) continue;
    const path = join(entry.parentPath, entry.name);
    const name = path.slice(root.length + 1).replaceAll("\\", "/");
    files[name === "_gitignore" ? ".gitignore" : name] = readFileSync(path, "utf-8");
  }
}

export interface Template {
  id: string;
  framework_id: string;
  /** File path -> file content */
  codeFiles: Record<string, string>;
}

export function getTemplate(id: string): Template | undefined {
  const entry = entries.find((entry) => entry.id === id);
  if (!entry) return undefined;
  const codeFiles: Record<string, string> = {};
  if (entry.base) addFiles(entry.base, codeFiles);
  addFiles(entry.id, codeFiles);
  return { id, framework_id: entry.framework_id, codeFiles };
}
