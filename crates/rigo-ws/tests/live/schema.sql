-- The part of packages/db/migrations this service reads, plus test rows.
CREATE TYPE project_visibility AS ENUM ('private', 'public');
CREATE TABLE projects (
  id uuid PRIMARY KEY, workspace_id uuid NOT NULL,
  visibility project_visibility NOT NULL DEFAULT 'private', deleted_at timestamptz
);
CREATE TYPE workspace_role AS ENUM ('owner', 'admin', 'member', 'viewer');
CREATE TABLE workspace_members (workspace_id uuid, user_id uuid, role workspace_role NOT NULL);
CREATE TABLE project_collaborators (project_id uuid, user_id uuid, role text NOT NULL);
-- Users 1-5: member, editor of project 1, stranger, workspace viewer, viewer of project 1.
INSERT INTO projects VALUES
  ('aaaaaaaa-0000-4000-8000-000000000001', 'bbbbbbbb-0000-4000-8000-000000000001', 'private', NULL),
  ('aaaaaaaa-0000-4000-8000-000000000002', 'bbbbbbbb-0000-4000-8000-000000000001', 'public', NULL),
  ('aaaaaaaa-0000-4000-8000-000000000003', 'bbbbbbbb-0000-4000-8000-000000000001', 'public', now());
INSERT INTO workspace_members VALUES
  ('bbbbbbbb-0000-4000-8000-000000000001', 'cccccccc-0000-4000-8000-000000000001', 'member'),
  ('bbbbbbbb-0000-4000-8000-000000000001', 'cccccccc-0000-4000-8000-000000000004', 'viewer');
INSERT INTO project_collaborators VALUES
  ('aaaaaaaa-0000-4000-8000-000000000001', 'cccccccc-0000-4000-8000-000000000002', 'editor'),
  ('aaaaaaaa-0000-4000-8000-000000000001', 'cccccccc-0000-4000-8000-000000000005', 'viewer');
-- Public projects for the leak test to churn through.
INSERT INTO projects
  SELECT ('dddddddd-0000-4000-8000-' || lpad(to_hex(n), 12, '0'))::uuid,
         'bbbbbbbb-0000-4000-8000-000000000001', 'public', NULL
  FROM generate_series(1, 200) n;
