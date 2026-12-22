import type { ProjectStatus, ProjectVisibility, WorkspacePlan, WorkspaceRole } from "@doable/shared";

export interface ProjectRow {
  id: string;
  workspace_id: string;
  name: string;
  slug: string;
  description: string | null;
  status: ProjectStatus;
  visibility: ProjectVisibility;
  github_repo_url: string | null;
  published_url: string | null;
  subdomain: string | null;
  thumbnail_url: string | null;
  template_id: string | null;
  folder_id: string | null;
  deleted_at: Date | null;
  git_initialized: boolean;
  created_at: Date;
  updated_at: Date;
}

export interface ProjectVersionRow {
  id: string;
  project_id: string;
  version_number: number;
  description: string | null;
  snapshot_data: Record<string, unknown> | null;
  commit_sha: string | null;
  bookmarked: boolean;
  created_by: string;
  created_at: Date;
}

export interface DeploymentRow {
  id: string;
  project_id: string;
  environment: string;
  status: string;
  url: string | null;
  build_log: string | null;
  error_message: string | null;
  version_number: number | null;
  adapter: string;
  deployed_by: string;
  build_time_ms: number | null;
  deploy_time_ms: number | null;
  started_at: Date | null;
  completed_at: Date | null;
  created_at: Date;
  updated_at: Date;
}

export interface WorkspaceRow {
  id: string;
  name: string;
  slug: string;
  description: string | null;
  avatar_url: string | null;
  owner_id: string;
  plan: WorkspacePlan;
  max_projects_override: number | null;
  created_at: Date;
  updated_at: Date;
}

export interface WorkspaceMemberRow {
  id: string;
  workspace_id: string;
  user_id: string;
  role: WorkspaceRole;
  invited_by: string | null;
  joined_at: Date;
}
