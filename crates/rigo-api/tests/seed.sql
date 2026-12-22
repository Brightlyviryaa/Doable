SET client_min_messages = warning;
TRUNCATE users CASCADE;
ALTER SEQUENCE workspace_log_filters_id_seq RESTART;
-- ani owns the first workspace, cici is a member of it, budi owns another.
INSERT INTO users (id, email, display_name) VALUES
  ('00000000-0000-4000-8000-00000000000a', 'ani@example.com', 'Ani'),
  ('00000000-0000-4000-8000-00000000000b', 'budi@example.com', 'Budi'),
  ('00000000-0000-4000-8000-00000000000c', 'cici@example.com', 'Cici');
INSERT INTO workspaces (id, name, slug, owner_id) VALUES
  ('10000000-0000-4000-8000-000000000001', 'One', 'one', '00000000-0000-4000-8000-00000000000a'),
  ('10000000-0000-4000-8000-000000000002', 'Two', 'two', '00000000-0000-4000-8000-00000000000b');
INSERT INTO workspace_members (workspace_id, user_id, role) VALUES
  ('10000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-00000000000a', 'owner'),
  ('10000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-00000000000c', 'viewer'),
  ('10000000-0000-4000-8000-000000000002', '00000000-0000-4000-8000-00000000000b', 'owner')
  ON CONFLICT DO NOTHING;
INSERT INTO projects (id, workspace_id, name, slug) VALUES
  ('20000000-0000-4000-8000-000000000001', '10000000-0000-4000-8000-000000000001', 'Shop', 'shop'),
  ('20000000-0000-4000-8000-000000000009', '10000000-0000-4000-8000-000000000002', 'Secret', 'secret');
INSERT INTO folders (id, workspace_id, name, parent_id, position, created_at) VALUES
  ('30000000-0000-4000-8000-000000000001', '10000000-0000-4000-8000-000000000001', 'Work', NULL, 1, '2026-01-02 03:04:05.678912+00'),
  ('30000000-0000-4000-8000-000000000002', '10000000-0000-4000-8000-000000000001', 'Drafts', NULL, 1, '2026-01-02 03:04:05+00'),
  ('30000000-0000-4000-8000-000000000009', '10000000-0000-4000-8000-000000000002', 'Other', NULL, 0, '2026-01-02 03:04:05+00');
INSERT INTO notifications (id, workspace_id, user_id, kind, title, body, link, is_read, created_at) VALUES
  ('40000000-0000-4000-8000-000000000001', '10000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-00000000000a', 'mention', 'New', 'Hi', '/x', false, '2026-01-03 00:00:00+00'),
  ('40000000-0000-4000-8000-000000000002', '10000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-00000000000a', 'system', 'Old', NULL, NULL, true, '2026-01-01 00:00:00+00'),
  ('40000000-0000-4000-8000-000000000003', '10000000-0000-4000-8000-000000000002', '00000000-0000-4000-8000-00000000000b', 'mention', 'Not yours', NULL, NULL, false, now());
INSERT INTO env_vars (id, workspace_id, project_id, scope, key, value_encrypted, is_secret, target, description, created_by, created_at, updated_at)
  SELECT id::uuid, workspace::uuid, project::uuid, CASE WHEN project IS NULL THEN 'workspace' ELSE 'project' END, key,
    pgp_sym_encrypt(value, 'doable-dev-encryption-key'), secret, target, '', '00000000-0000-4000-8000-00000000000a', '2026-01-02+00', '2026-01-02+00'
  FROM (VALUES
    ('70000000-0000-4000-8000-000000000001', '10000000-0000-4000-8000-000000000001', NULL, 'URL', 'of the workspace', false, 'all'),
    ('70000000-0000-4000-8000-000000000002', '10000000-0000-4000-8000-000000000001', NULL, 'KEY', 'only here', true, 'production'),
    ('70000000-0000-4000-8000-000000000003', '10000000-0000-4000-8000-000000000001', '20000000-0000-4000-8000-000000000001', 'URL', 'of the project', true, 'all'),
    ('70000000-0000-4000-8000-000000000009', '10000000-0000-4000-8000-000000000002', NULL, 'URL', 'of others', true, 'all')
  ) AS given (id, workspace, project, key, value, secret, target);
INSERT INTO context_skills (id, scope, workspace_id, project_id, user_id, skill_name, skill_content, created_at, updated_at) VALUES
  ('80000000-0000-4000-8000-000000000001', 'workspace', '10000000-0000-4000-8000-000000000001', NULL, NULL, 'Shared', '# Shared', '2026-01-02+00', '2026-01-02+00'),
  ('80000000-0000-4000-8000-000000000002', 'project', '10000000-0000-4000-8000-000000000001', '20000000-0000-4000-8000-000000000001', NULL, 'Shop only', '# Shop', '2026-01-02+00', '2026-01-02+00'),
  ('80000000-0000-4000-8000-000000000003', 'user', '10000000-0000-4000-8000-000000000001', NULL, '00000000-0000-4000-8000-00000000000c', 'Of Cici', '# Cici', '2026-01-02+00', '2026-01-02+00'),
  ('80000000-0000-4000-8000-000000000009', 'workspace', '10000000-0000-4000-8000-000000000002', NULL, NULL, 'Of others', '# Others', '2026-01-02+00', '2026-01-02+00');
INSERT INTO context_skill_files (id, skill_id, file_path, content, created_at, updated_at) VALUES
  ('80000000-0000-4000-8000-000000000005', '80000000-0000-4000-8000-000000000001', 'docs/a.md', 'é🔑x', '2026-01-02+00', '2026-01-02+00');
INSERT INTO context_rules (id, scope, workspace_id, rule_name, file_patterns, content, created_at, updated_at) VALUES
  ('90000000-0000-4000-8000-000000000001', 'workspace', '10000000-0000-4000-8000-000000000001', 'Style', '{"*.ts","a \"b\""}', 'Short', '2026-01-02+00', '2026-01-02+00'),
  ('90000000-0000-4000-8000-000000000009', 'workspace', '10000000-0000-4000-8000-000000000002', 'Of others', '{}', 'Others', '2026-01-02+00', '2026-01-02+00');
