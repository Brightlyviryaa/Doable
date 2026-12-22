import { join, resolve } from "node:path";

const PROJECTS_ROOT = resolve(process.env.DOABLE_PROJECTS_DIR ?? join(process.cwd(), "projects"));

export function getProjectPath(projectId: string): string {
  return join(PROJECTS_ROOT, projectId);
}
