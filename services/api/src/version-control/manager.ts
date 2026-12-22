import { sql } from "../db/index.js";
import type { ProjectVersionRow } from "@doable/db";
import { createSnapshot, snapshotToJson } from "./snapshot.js";

// ─── Types ──────────────────────────────────────────────────

interface CreateVersionOpts {
  description?: string;
  createdBy: string;
}

// ─── Version Manager ────────────────────────────────────────

async function createVersion(
  projectId: string,
  projectPath: string,
  opts: CreateVersionOpts
): Promise<ProjectVersionRow> {
  // Get next version number
  const [latest] = await sql<[{ max_version: number | null }]>`
    SELECT MAX(version_number) as max_version
    FROM project_versions
    WHERE project_id = ${projectId}
  `;
  const nextVersion = (latest?.max_version ?? 0) + 1;

  // Create snapshot of current project state
  const snapshot = await createSnapshot(projectPath);
  const snapshotData = snapshotToJson(snapshot);

  const [version] = await sql<ProjectVersionRow[]>`
    INSERT INTO project_versions (project_id, version_number, description, snapshot_data, created_by)
    VALUES (
      ${projectId},
      ${nextVersion},
      ${opts.description ?? null},
      ${sql.json(snapshotData as unknown as Record<string, never>)},
      ${opts.createdBy}
    )
    RETURNING *
  `;

  return version!;
}

export async function autoVersion(
  projectId: string,
  projectPath: string,
  description: string,
  createdBy: string
): Promise<ProjectVersionRow> {
  return createVersion(projectId, projectPath, {
    description: `[Auto] ${description}`,
    createdBy,
  });
}
