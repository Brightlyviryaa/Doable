-- The accounts that people have in the apps of users, apart from those of this
-- platform. The API made this table when it was first needed.
CREATE TABLE IF NOT EXISTS app_end_users (
  id            uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  project_id    uuid NOT NULL,
  email         text NOT NULL,
  name          text,
  password_hash text NOT NULL,
  is_admin      boolean NOT NULL DEFAULT false,
  created_at    timestamptz NOT NULL DEFAULT now(),
  UNIQUE (project_id, email)
);
ALTER TABLE app_end_users ADD COLUMN IF NOT EXISTS is_admin boolean NOT NULL DEFAULT false;
-- They stayed when a project was deleted.
DELETE FROM app_end_users WHERE project_id NOT IN (SELECT id FROM projects);
ALTER TABLE app_end_users DROP CONSTRAINT IF EXISTS app_end_users_project_id_fkey;
ALTER TABLE app_end_users ADD CONSTRAINT app_end_users_project_id_fkey
  FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE;
