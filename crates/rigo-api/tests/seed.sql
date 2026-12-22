SET client_min_messages = warning;
TRUNCATE users, ai_sessions, email_queue, email_config, plans CASCADE;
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
INSERT INTO mcp_connectors (id, workspace_id, created_by, name, server_url, server_args, created_at, updated_at) VALUES
  ('b0000000-0000-4000-8000-000000000001', '10000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-00000000000a', 'Mail', 'https://mail.example', '["-y", 1.50]', '2026-01-02+00', '2026-01-02+00'),
  ('b0000000-0000-4000-8000-000000000009', '10000000-0000-4000-8000-000000000002', '00000000-0000-4000-8000-00000000000b', 'Of others', 'https://others.example', '[]', '2026-01-02+00', '2026-01-02+00');
INSERT INTO mcp_connectors (id, workspace_id, project_id, created_by, scope, name, transport_type, server_url, server_command, status, capabilities_cache, error_message, created_at, updated_at) VALUES
  ('b0000000-0000-4000-8000-000000000002', '10000000-0000-4000-8000-000000000001', NULL, '00000000-0000-4000-8000-00000000000a', 'user', 'Of Ani', 'streamable_http', 'http://127.0.0.1:1/mcp', NULL, 'active', '{"tools":{"count":1,"list":[{"name":"send","description":"Sends"}]}}', NULL, '2026-01-02+00', '2026-01-02+00'),
  ('b0000000-0000-4000-8000-000000000003', '10000000-0000-4000-8000-000000000001', NULL, '00000000-0000-4000-8000-00000000000c', 'user', 'Of Cici', 'http_sse', 'https://sse.example/sse', NULL, 'inactive', '{"tools":{"count":1,"list":[{"name":"read"}]}}', NULL, '2026-01-02+00', '2026-01-02+00'),
  ('b0000000-0000-4000-8000-000000000004', '10000000-0000-4000-8000-000000000001', '20000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-00000000000a', 'project', 'Doable Per-App Database', 'stdio', NULL, 'builtin:data', 'active', '{"tools":{"listChanged":false}}', NULL, '2026-01-02+00', '2026-01-02+00'),
  ('b0000000-0000-4000-8000-000000000007', '10000000-0000-4000-8000-000000000001', NULL, '00000000-0000-4000-8000-00000000000a', 'user', 'Broken', 'streamable_http', 'https://broken.example/mcp', NULL, 'error', NULL, 'It broke', '2026-01-02+00', '2026-01-02+00');
INSERT INTO environments (id, workspace_id, created_by, name, description, is_template, scope, project_id, created_at, updated_at) VALUES
  ('a0000000-0000-4000-8000-000000000001', '10000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-00000000000a', 'Web', 'Sites', false, 'workspace', NULL, '2026-01-02+00', '2026-01-02+00'),
  ('a0000000-0000-4000-8000-000000000002', '10000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-00000000000a', 'Of the shop', '', false, 'project', '20000000-0000-4000-8000-000000000001', '2026-01-02+00', '2026-01-02+00'),
  ('a0000000-0000-4000-8000-000000000003', '10000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-00000000000a', 'Applied', NULL, false, 'user', NULL, '2026-01-02+00', '2026-01-02+00'),
  ('a0000000-0000-4000-8000-000000000008', '10000000-0000-4000-8000-000000000002', '00000000-0000-4000-8000-00000000000b', 'Template', 'For all', true, 'workspace', NULL, '2026-01-02+00', '2026-01-02+00'),
  ('a0000000-0000-4000-8000-000000000009', '10000000-0000-4000-8000-000000000002', '00000000-0000-4000-8000-00000000000b', 'Of others', '', false, 'workspace', NULL, '2026-01-02+00', '2026-01-02+00');
INSERT INTO workspace_environments (id, workspace_id, environment_id, applied_at) VALUES
  ('a0000000-0000-4000-8000-000000000005', '10000000-0000-4000-8000-000000000001', 'a0000000-0000-4000-8000-000000000003', '2026-01-02+00');
INSERT INTO environment_skill_refs (id, environment_id, skill_id) VALUES ('a0000000-0000-4000-8000-00000000000a', 'a0000000-0000-4000-8000-000000000001', '80000000-0000-4000-8000-000000000001'), ('a0000000-0000-4000-8000-00000000000b', 'a0000000-0000-4000-8000-000000000008', '80000000-0000-4000-8000-000000000009');
INSERT INTO environment_rule_refs (id, environment_id, rule_id) VALUES ('a0000000-0000-4000-8000-00000000000c', 'a0000000-0000-4000-8000-000000000001', '90000000-0000-4000-8000-000000000001');
INSERT INTO environment_connector_refs (id, environment_id, connector_id) VALUES ('a0000000-0000-4000-8000-00000000000d', 'a0000000-0000-4000-8000-000000000001', 'b0000000-0000-4000-8000-000000000001'), ('a0000000-0000-4000-8000-00000000000e', 'a0000000-0000-4000-8000-000000000008', 'b0000000-0000-4000-8000-000000000009');
INSERT INTO environment_knowledge (id, environment_id, filename, content, created_at, updated_at) VALUES
  ('c0000000-0000-4000-8000-000000000001', 'a0000000-0000-4000-8000-000000000001', 'a b.md', 'Known', '2026-01-02+00', '2026-01-02+00'), ('c0000000-0000-4000-8000-000000000008', 'a0000000-0000-4000-8000-000000000008', 'all.md', 'For all', '2026-01-02+00', '2026-01-02+00');
INSERT INTO environment_instructions (id, environment_id, filename, content, created_at) VALUES
  ('c0000000-0000-4000-8000-000000000002', 'a0000000-0000-4000-8000-000000000001', 'do.md', 'Do it', '2026-01-02+00'), ('c0000000-0000-4000-8000-000000000009', 'a0000000-0000-4000-8000-000000000009', 'others.md', 'Others', '2026-01-02+00');
INSERT INTO project_api_keys (id, project_id, key_hash, key_prefix, tier, label, created_by, allowed_tools, created_at) VALUES
  ('d0000000-0000-4000-8000-000000000001', '20000000-0000-4000-8000-000000000001', 'hash', 'dpk_c_x1', 'client', NULL, '00000000-0000-4000-8000-00000000000a', '{mail.send}', '2026-01-02+00'),
  ('d0000000-0000-4000-8000-000000000002', '20000000-0000-4000-8000-000000000001', 'hash2', 'dpk_s_x2', 'server', 'Of the server', '00000000-0000-4000-8000-00000000000a', NULL, '2026-01-03+00'),
  ('d0000000-0000-4000-8000-000000000009', '20000000-0000-4000-8000-000000000009', 'hash9', 'dpk_s_x9', 'server', 'Of others', '00000000-0000-4000-8000-00000000000b', NULL, '2026-01-03+00');
-- dodi runs the platform, and is an admin of the first workspace.
INSERT INTO users (id, email, display_name, is_platform_admin) VALUES ('00000000-0000-4000-8000-00000000000d', 'dodi@example.com', '', true);
INSERT INTO workspace_members (workspace_id, user_id, role) VALUES ('10000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-00000000000d', 'admin');
INSERT INTO github_copilot_accounts (id, workspace_id, label, github_login, encrypted_token, added_by, created_at) VALUES
  ('e1000000-0000-4000-8000-000000000001', '10000000-0000-4000-8000-000000000001', 'Kantor', 'kantor', 'x', '00000000-0000-4000-8000-00000000000a', '2026-01-02+00'),
  ('e1000000-0000-4000-8000-000000000002', '10000000-0000-4000-8000-000000000002', 'Kantor', 'kantor', 'x', '00000000-0000-4000-8000-00000000000b', '2026-01-03+00'),
  ('e1000000-0000-4000-8000-000000000003', '10000000-0000-4000-8000-000000000002', 'Unused', 'unused', 'x', '00000000-0000-4000-8000-00000000000d', '2026-01-04+00');
INSERT INTO ai_providers (id, workspace_id, label, provider_type, base_url, added_by, created_at) VALUES
  ('e2000000-0000-4000-8000-000000000001', '10000000-0000-4000-8000-000000000001', 'Sendiri', 'openai', 'https://ai.example', '00000000-0000-4000-8000-00000000000d', '2026-01-02+00'),
  ('e2000000-0000-4000-8000-000000000002', '10000000-0000-4000-8000-000000000002', 'Sendiri', 'openai', 'https://ai.example', '00000000-0000-4000-8000-00000000000d', '2026-01-03+00'),
  ('e2000000-0000-4000-8000-000000000003', '10000000-0000-4000-8000-000000000002', 'Lain', 'anthropic', 'https://ai.example', '00000000-0000-4000-8000-00000000000b', '2026-01-04+00');
INSERT INTO ai_usage_log (user_id, workspace_id, project_id, provider, provider_label, model, mode, prompt_tokens,
  completion_tokens, thinking_tokens, cached_tokens, total_tokens, tool_call_count, estimated_cost_usd,
  credits_consumed, duration_ms, copilot_account_id, byok_provider_id, created_at) VALUES
  ('00000000-0000-4000-8000-00000000000a', '10000000-0000-4000-8000-000000000001', '20000000-0000-4000-8000-000000000001', 'copilot', '', 'gpt-x', 'agent', 100, 20, 3, 50, 123, 2, 0.012345, 1, 1000, 'e1000000-0000-4000-8000-000000000001', NULL, '2026-03-01 05:10+00'),
  ('00000000-0000-4000-8000-00000000000a', '10000000-0000-4000-8000-000000000001', '20000000-0000-4000-8000-000000000001', 'copilot', 'Copilot', 'gpt-y', 'plan', 7, 2, NULL, NULL, 9, NULL, 0.1, 2, 2001, 'e1000000-0000-4000-8000-000000000001', NULL, '2026-03-02 05:20+00'),
  ('00000000-0000-4000-8000-00000000000a', '10000000-0000-4000-8000-000000000001', NULL, 'openai', 'Sendiri', 'gpt-x', NULL, 1000, 500, 0, 0, 1500, 0, 1.5, 0, NULL, NULL, 'e2000000-0000-4000-8000-000000000001', '2026-03-09 23:59+00'),
  ('00000000-0000-4000-8000-00000000000a', '10000000-0000-4000-8000-000000000001', NULL, 'local', NULL, NULL, 'agent', NULL, NULL, NULL, NULL, NULL, 0, NULL, NULL, NULL, NULL, NULL, '2026-04-01 00:00+00'),
  ('00000000-0000-4000-8000-00000000000c', '10000000-0000-4000-8000-000000000001', '20000000-0000-4000-8000-000000000001', 'openai', 'Sendiri', 'gpt-z', 'agent', 1, 1, 1, 1, 77, 1, 0.000001, 1, 10, NULL, 'e2000000-0000-4000-8000-000000000001', '2026-03-05 12:00+00'),
  ('00000000-0000-4000-8000-00000000000b', '10000000-0000-4000-8000-000000000002', NULL, 'anthropic', 'Lain', 'big', 'agent', 5000000, 1, 1, 1, 2000000000, 1, 99.999999, 5, 10, NULL, 'e2000000-0000-4000-8000-000000000003', '2026-03-06 12:00+00'),
  ('00000000-0000-4000-8000-00000000000b', '10000000-0000-4000-8000-000000000002', NULL, 'anthropic', 'Lain', 'big', 'agent', 5000000, 1, 1, 1, 2000000000, 1, 99.999999, 5, 10, NULL, 'e2000000-0000-4000-8000-000000000003', '2026-03-07 12:00+00'),
  ('00000000-0000-4000-8000-00000000000b', '10000000-0000-4000-8000-000000000002', NULL, 'copilot', 'Copilot', 'gpt-x', 'agent', 5, 5, 0, 0, 40, 1, 0.2, 5, 11, 'e1000000-0000-4000-8000-000000000002', NULL, '2026-03-07 13:00+00'),
  ('00000000-0000-4000-8000-00000000000a', '10000000-0000-4000-8000-000000000001', '20000000-0000-4000-8000-000000000001', 'copilot', 'Copilot', 'gpt-x', 'agent', 10, 20, 0, 5, 30, 1, 0.25, 1, 333, 'e1000000-0000-4000-8000-000000000001', NULL, now()),
  ('00000000-0000-4000-8000-00000000000a', '10000000-0000-4000-8000-000000000001', NULL, 'copilot', 'Copilot', 'gpt-y', 'plan', 1, 2, 0, 5, 3, 1, 0.05, 1, NULL, 'e1000000-0000-4000-8000-000000000001', NULL, now());
INSERT INTO credit_balances (user_id, workspace_id, daily_credits, daily_credits_used, monthly_credits, monthly_credits_used, plan_type)
  VALUES ('00000000-0000-4000-8000-00000000000a', '10000000-0000-4000-8000-000000000001', 50, 3, 500, 40, 'pro')
  ON CONFLICT (user_id, workspace_id) DO UPDATE SET daily_credits = 50, daily_credits_used = 3, monthly_credits = 500,
    monthly_credits_used = 40, plan_type = 'pro';
INSERT INTO workspace_ai_settings (workspace_id, default_system_prompt, default_embedding_model) VALUES ('10000000-0000-4000-8000-000000000002', 'Jawab singkat', 'embed');
INSERT INTO workspace_sandbox_rules (id, workspace_id, rule_type, pattern, action, priority, created_by, created_at) VALUES
  ('e3000000-0000-4000-8000-000000000001', '10000000-0000-4000-8000-000000000001', 'network', '*.example', 'allow', 5, '00000000-0000-4000-8000-00000000000a', '2026-01-02+00'),
  ('e3000000-0000-4000-8000-000000000002', '10000000-0000-4000-8000-000000000001', 'tool', 'bash', 'deny', 1, '00000000-0000-4000-8000-00000000000a', '2026-01-02+00'),
  ('e3000000-0000-4000-8000-000000000009', '10000000-0000-4000-8000-000000000002', 'tool', 'bash', 'deny', 1, '00000000-0000-4000-8000-00000000000b', '2026-01-02+00');
INSERT INTO audit_sandbox_spawn (id, workspace_id, profile_id, backend_id, composers, command, args, started_at) VALUES
  ('e3000000-0000-4000-8000-000000000003', '10000000-0000-4000-8000-000000000001', 'ai-bash', 'bwrap', '{a,b}', 'ls', '["-l"]', '2026-01-02+00'),
  ('e3000000-0000-4000-8000-000000000004', '10000000-0000-4000-8000-000000000001', 'install', 'bwrap', '{}', 'npm', '[]', '2026-01-03+00');
UPDATE users SET created_at = '2026-01-01'::date + strpos('abcd', right(id::text, 1));
UPDATE workspaces SET created_at = '2026-01-01+00';
UPDATE credit_balances SET daily_reset_at = '2099-01-01+00', monthly_reset_at = '2099-01-01+00';
DELETE FROM platform_plan_limits;
INSERT INTO platform_plan_limits (plan, max_projects, max_file_size, custom_domains, updated_at) VALUES
  ('free', NULL, NULL, NULL, '2026-01-02+00'), ('pro', 30, 1073741824, false, '2026-01-02+00'), ('enterprise', NULL, NULL, NULL, '2026-01-02+00');
DELETE FROM mode_tool_config;
INSERT INTO mode_tool_config (mode, allowed_tools, description, updated_by, updated_at) VALUES
  ('plan', '{read_file}', NULL, '00000000-0000-4000-8000-00000000000d', '2026-01-02+00');
INSERT INTO user_feature_overrides (user_id, feature_key, enabled)
  SELECT '00000000-0000-4000-8000-00000000000a', min(feature_key), false FROM feature_flags;
INSERT INTO marketplace_listings (id, environment_id, publisher_id, title, slug, status, tags, avg_rating, created_at, updated_at) VALUES
  ('e4000000-0000-4000-8000-000000000001', 'a0000000-0000-4000-8000-000000000008', '00000000-0000-4000-8000-00000000000b', 'Dijual', 'dijual', 'pending', '{a}', 4.5, '2026-01-02+00', '2026-01-02+00'),
  ('e4000000-0000-4000-8000-000000000002', 'a0000000-0000-4000-8000-000000000009', '00000000-0000-4000-8000-00000000000b', 'Lain', 'lain', 'draft', '{}', 0, '2026-01-02+00', '2026-01-02+00');
INSERT INTO marketplace_moderation_queue (id, listing_id, version, reason, manifest_summary, status, submitted_by, submitted_at) VALUES
  ('e4000000-0000-4000-8000-000000000003', 'e4000000-0000-4000-8000-000000000001', '1.0.0', 'New', '{"n": 1.0}', 'pending', '00000000-0000-4000-8000-00000000000b', '2026-01-02+00'),
  ('e4000000-0000-4000-8000-000000000004', 'e4000000-0000-4000-8000-000000000002', '1.0.0', 'New', NULL, 'pending', '00000000-0000-4000-8000-00000000000b', '2026-01-03+00'),
  ('e4000000-0000-4000-8000-000000000005', 'e4000000-0000-4000-8000-000000000002', '0.9.0', 'Old', NULL, 'withdrawn', '00000000-0000-4000-8000-00000000000b', '2026-01-01+00');
INSERT INTO marketplace_reports (id, listing_id, reporter_id, reason, detail, created_at) VALUES
  ('e4000000-0000-4000-8000-000000000006', 'e4000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-00000000000c', 'spam', 'Iklan', '2026-01-02+00'), ('e4000000-0000-4000-8000-000000000007', 'e4000000-0000-4000-8000-000000000002', '00000000-0000-4000-8000-00000000000a', 'broken', NULL, '2026-01-03+00');
INSERT INTO marketplace_admin_actions (id, listing_id, admin_id, action, created_at) VALUES
  ('e4000000-0000-4000-8000-000000000008', 'e4000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-00000000000d', 'restore', '2026-01-02+00');
DELETE FROM feature_flags WHERE feature_key = 'uji';
INSERT INTO feature_flags (feature_key, label, description, enabled, min_plan, min_role, created_at, updated_at) VALUES
  ('code_editor', 'Code Editor', 'Edit', true, 'pro', NULL, '2026-01-02+00', '2026-01-02+00'),
  ('ai_settings', 'AI Settings', NULL, true, NULL, 'admin', '2026-01-02+00', '2026-01-02+00'),
  ('version_history', 'Version History', NULL, false, NULL, NULL, '2026-01-02+00', '2026-01-02+00')
  ON CONFLICT (feature_key) DO UPDATE SET label = excluded.label, description = excluded.description,
    enabled = excluded.enabled, min_plan = excluded.min_plan, min_role = excluded.min_role,
    created_at = excluded.created_at, updated_at = excluded.updated_at;
DELETE FROM platform_settings;
TRUNCATE admin_audit_log RESTART IDENTITY;
DELETE FROM platform_config WHERE key IN ('enabled_frameworks', 'default_framework', 'signup_approval');
DELETE FROM blocked_signup_emails;
INSERT INTO blocked_signup_emails (email, reason, blocked_at, blocked_by) VALUES
  ('jahat@example.com', 'Iklan', '2026-01-02+00', '00000000-0000-4000-8000-00000000000d'), ('lama@example.com', NULL, '2026-01-01+00', NULL);
UPDATE users SET approval_status = 'pending', github_id = 'cici' WHERE id = '00000000-0000-4000-8000-00000000000c';
INSERT INTO user_mfa_factors (user_id, secret_ciphertext, verified_at, last_used_at, created_at) VALUES
  ('00000000-0000-4000-8000-00000000000a', 'x', '2026-01-02+00', '2026-01-03+00', '2026-01-02+00'),
  ('00000000-0000-4000-8000-00000000000b', 'x', '2026-01-04+00', NULL, '2026-01-02+00'),
  ('00000000-0000-4000-8000-00000000000c', 'x', NULL, NULL, '2026-01-02+00');
INSERT INTO mfa_recovery_codes (user_id, code_hash, used_at) VALUES
  ('00000000-0000-4000-8000-00000000000a', 'a', NULL), ('00000000-0000-4000-8000-00000000000a', 'b', '2026-01-02+00');
INSERT INTO chat_traces (id, project_id, user_id, workspace_id, session_id, turn_started_at, turn_ended_at, duration_ms, ttft_ms, tool_call_count, total_tokens, estimated_cost_usd, model, events, status, created_at, otel_trace_id) VALUES
  ('e5000000-0000-4000-8000-000000000001', '20000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-00000000000a', '10000000-0000-4000-8000-000000000001', 's', '2026-01-02+00', '2026-01-02 00:01+00', 60000, 125, 3, 900, 0.0125, 'm', '[{"t": 1.0}]', 'completed', '2026-01-02+00', '0123456789abcdef0123'),
  ('e5000000-0000-4000-8000-000000000002', '20000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-00000000000a', '10000000-0000-4000-8000-000000000001', NULL, '2026-01-03+00', NULL, NULL, NULL, 0, NULL, NULL, NULL, '[]', 'error', '2026-01-03+00', NULL),
  ('e5000000-0000-4000-8000-000000000009', '20000000-0000-4000-8000-000000000009', '00000000-0000-4000-8000-00000000000b', '10000000-0000-4000-8000-000000000002', NULL, '2026-01-03+00', NULL, NULL, NULL, 0, NULL, NULL, NULL, '[]', 'error', '2026-01-03+00', NULL);
DELETE FROM traces; DELETE FROM spans; DELETE FROM trace_logs;
INSERT INTO traces (trace_id, started_at, ended_at, duration_ms, workspace_id, user_id, project_id, root_span_name, status, error_count, span_count, services) VALUES
  ('0123456789abcdef0123', '2026-01-02+00', '2026-01-02 00:01+00', 60000, '10000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-00000000000a', '20000000-0000-4000-8000-000000000001', 'POST /chat', 'ok', 0, 2, '{api,ws}'),
  ('0123456789abcdef0124', '2026-01-03+00', NULL, NULL, NULL, NULL, NULL, 'GET /health', 'error', 1, 0, '{}');
INSERT INTO spans (span_id, trace_id, parent_span_id, name, service, kind, started_at, duration_ms, status_code, attributes, events) VALUES
  ('s2', '0123456789abcdef0123', 's1', 'query', 'api', 'client', '2026-01-02 00:00:01+00', 5, 'OK', '{"n": 2.0}', '[]'),
  ('s1', '0123456789abcdef0123', NULL, 'POST /chat', 'api', 'server', '2026-01-02+00', 60000, 'OK', NULL, NULL);
INSERT INTO trace_logs (id, ts, trace_id, service, level, message, attributes) VALUES
  (7, '2026-01-02+00', '0123456789abcdef0123', 'api', 'info', 'halo', '{"a": 1}');
INSERT INTO workspace_invites (id, workspace_id, email, role, token, invited_by, expires_at, accepted_at, created_at) VALUES
  ('e6000000-0000-4000-8000-000000000001', '10000000-0000-4000-8000-000000000001', 'budi@example.com', 'member', 'budi', '00000000-0000-4000-8000-00000000000a', '2099-01-01+00', NULL, '2026-01-02+00'),
  ('e6000000-0000-4000-8000-000000000002', '10000000-0000-4000-8000-000000000001', '__invite_link__', 'viewer', 'link', '00000000-0000-4000-8000-00000000000a', '2099-01-01+00', NULL, '2026-01-03+00'),
  ('e6000000-0000-4000-8000-000000000003', '10000000-0000-4000-8000-000000000001', 'budi@example.com', 'admin', 'old', '00000000-0000-4000-8000-00000000000a', '2020-01-01+00', NULL, '2026-01-04+00'),
  ('e6000000-0000-4000-8000-000000000004', '10000000-0000-4000-8000-000000000001', 'budi@example.com', 'admin', 'used', '00000000-0000-4000-8000-00000000000a', '2099-01-01+00', '2026-01-04+00', '2026-01-04+00'),
  ('e6000000-0000-4000-8000-000000000009', '10000000-0000-4000-8000-000000000002', 'ani@example.com', 'member', 'two', '00000000-0000-4000-8000-00000000000b', '2099-01-01+00', NULL, '2026-01-02+00');
UPDATE workspace_members m SET joined_at = '2026-01-01+00'::timestamptz + (SELECT count(*) FROM users u WHERE u.id <= m.user_id) * interval '1 day';
DELETE FROM page_views; DELETE FROM analytics_events; DELETE FROM analytics_settings;
INSERT INTO page_views (project_id, visitor_id, session_id, path, referrer, device_type, duration_ms, created_at)
  SELECT '20000000-0000-4000-8000-000000000001', 'v' || n % 7, 's' || n % 11, CASE WHEN n % 5 = 0 THEN '/shop' ELSE '/' END,
    (ARRAY[NULL, 'https://www.google.com/', 'https://x.com/a', 'https://www.toko.example.com/b', 'https://github.com/c'])[CASE WHEN n < 12 THEN 1 WHEN n < 17 THEN 2 WHEN n < 20 THEN 3 WHEN n < 22 THEN 4 ELSE 5 END],
    CASE WHEN n % 7 < 4 THEN 'desktop' WHEN n % 7 < 6 THEN 'mobile' END, n * 100, now() - n * interval '30 hours'
  FROM generate_series(0, 22) n;
INSERT INTO page_views (project_id, visitor_id, session_id, path, duration_ms, created_at)
  SELECT '20000000-0000-4000-8000-000000000001', 'w' || n, 'w' || n, '/', 700, now() - interval '40 days' FROM generate_series(1, 3) n;
INSERT INTO analytics_events (project_id, session_id, event_type, path, device_type, browser, os, duration, event_data, timestamp)
  SELECT p.id, 's' || n % 6, CASE WHEN n % 3 = 2 THEN 'custom' ELSE 'page_view' END, CASE WHEN n % 4 = 0 THEN '/a' ELSE '/b' END,
    CASE WHEN n % 6 < 4 THEN 'desktop' ELSE 'mobile' END, CASE WHEN n % 6 < 5 THEN 'Chrome' ELSE NULL END,
    CASE WHEN n % 6 < 4 THEN 'Linux' ELSE 'iOS' END, n * 10,
    CASE WHEN n = 2 THEN '{"name": "beli"}'::jsonb WHEN n % 3 = 2 THEN '{"name": "lihat"}' END, now() - n * interval '20 hours'
  FROM generate_series(0, 9) n, projects p WHERE p.id IN ('20000000-0000-4000-8000-000000000001', '20000000-0000-4000-8000-000000000009');
INSERT INTO marketplace_listings (id, environment_id, publisher_id, category_id, title, slug, short_desc, status, tags, avg_rating, install_count, featured, published_at, created_at, updated_at)
  SELECT id::uuid, env::uuid, '00000000-0000-4000-8000-00000000000b', (SELECT id FROM marketplace_categories ORDER BY slug LIMIT 1), title, lower(title), 'Untuk ' || title, 'published', tags::text[], rating, installs, featured, at::timestamptz, '2026-01-02+00', at::timestamptz
  FROM (VALUES
    ('e5000000-0000-4000-8000-000000000001', 'a0000000-0000-4000-8000-000000000008', 'Laris', '{a,b}', 3.25, 9, true, '2026-01-03+00'),
    ('e5000000-0000-4000-8000-000000000002', 'a0000000-0000-4000-8000-000000000008', 'Baru', '{b}', 5, 1, false, '2026-01-05+00'),
    ('e5000000-0000-4000-8000-000000000003', 'a0000000-0000-4000-8000-000000000009', 'Kosong', '{}', 0, 0, false, '2026-01-04+00')
  ) AS given (id, env, title, tags, rating, installs, featured, at);
INSERT INTO marketplace_reviews (id, listing_id, user_id, rating, title, body, created_at) VALUES
  ('e6000000-0000-4000-8000-000000000001', 'e5000000-0000-4000-8000-000000000002', '00000000-0000-4000-8000-00000000000c', 5, 'Bagus', '', '2026-01-06+00');
UPDATE marketplace_listings SET updated_at = published_at WHERE id::text LIKE 'e5%';
INSERT INTO public_projects (id, project_id, title, description, category, remix_count, view_count, featured, published_at, shared_by, updated_at) VALUES
  ('e7000000-0000-4000-8000-000000000001', '20000000-0000-4000-8000-000000000009', 'Rahasia', 'Toko % kecil', 'shop', 1, 5, true, '2026-01-02+00', '00000000-0000-4000-8000-00000000000b', '2026-01-02+00');
INSERT INTO project_files (project_id, file_path, content) VALUES ('20000000-0000-4000-8000-000000000009', 'index.html', '<h1>'), ('20000000-0000-4000-8000-000000000009', 'src/a.ts', 'a');
INSERT INTO credit_usage_log (id, user_id, workspace_id, project_id, credits_consumed, action_type, model, created_at) VALUES
  ('e8000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-00000000000a', '10000000-0000-4000-8000-000000000001', '20000000-0000-4000-8000-000000000001', 2, 'chat', 'm', now() - interval '1 second'),
  ('e8000000-0000-4000-8000-000000000002', '00000000-0000-4000-8000-00000000000c', '10000000-0000-4000-8000-000000000001', NULL, 3, 'chat', NULL, now() - interval '2 seconds'),
  ('e8000000-0000-4000-8000-000000000003', '00000000-0000-4000-8000-00000000000a', '10000000-0000-4000-8000-000000000001', NULL, 4, 'chat', NULL, '2026-01-05+00');
UPDATE projects SET subdomain = 'toko-dua' WHERE id = '20000000-0000-4000-8000-000000000009';
INSERT INTO custom_domains (id, project_id, domain, status, cname_target, created_by, created_at) VALUES
  ('e9000000-0000-4000-8000-000000000001', '20000000-0000-4000-8000-000000000009', 'toko.example.com', 'active', 'test.cfargotunnel.com', '00000000-0000-4000-8000-00000000000b', '2026-01-02+00'),
  ('e9000000-0000-4000-8000-000000000002', '20000000-0000-4000-8000-000000000001', 'ani.invalid', 'pending', 'test.cfargotunnel.com', '00000000-0000-4000-8000-00000000000a', '2026-01-02+00');
-- One of cici alone, and one of dodi.
INSERT INTO ai_providers (id, workspace_id, label, provider_type, base_url, scope, owner_user_id, added_by, created_at) VALUES
  ('e2000000-0000-4000-8000-000000000004', '10000000-0000-4000-8000-000000000001', 'Punya cici', 'openai', 'https://ai.example/v1', 'user', '00000000-0000-4000-8000-00000000000c', '00000000-0000-4000-8000-00000000000c', '2026-01-05+00'),
  ('e2000000-0000-4000-8000-000000000005', '10000000-0000-4000-8000-000000000001', 'Punya dodi', 'openai', 'https://ai.example/v1', 'user', '00000000-0000-4000-8000-00000000000d', '00000000-0000-4000-8000-00000000000d', '2026-01-05+00');
INSERT INTO github_copilot_accounts (id, workspace_id, label, github_login, encrypted_token, scope, owner_user_id, added_by, created_at) VALUES
  ('e1000000-0000-4000-8000-000000000004', '10000000-0000-4000-8000-000000000001', 'Punya cici', 'cici', 'x', 'user', '00000000-0000-4000-8000-00000000000c', '00000000-0000-4000-8000-00000000000c', '2026-01-05+00');
UPDATE github_copilot_accounts SET encrypted_token = pgp_sym_encrypt('ghu_' || github_login, 'doable-dev-encryption-key');
UPDATE ai_providers SET encrypted_api_key = pgp_sym_encrypt('sk-' || label, 'doable-dev-encryption-key');
INSERT INTO ai_provider_models (provider_id, model_id, display_name, context_window, created_at) VALUES
  ('e2000000-0000-4000-8000-000000000001', 'gpt-x', 'GPT X', 1000, '2026-01-02+00'), ('e2000000-0000-4000-8000-000000000001', 'gpt-a', NULL, NULL, '2026-01-02+00');
DELETE FROM platform_ai_defaults;
INSERT INTO platform_ai_defaults (plan, source, provider_id, provider_model, created_at, updated_at) VALUES
  ('pro', 'custom', 'e2000000-0000-4000-8000-000000000003', 'big', '2026-01-02+00', '2026-01-02+00'),
  ('free', 'copilot', NULL, NULL, '2026-01-02+00', '2026-01-02+00');
INSERT INTO project_versions (id, project_id, version_number, description, snapshot_data, bookmarked, created_by, created_at) VALUES
  ('f1000000-0000-4000-8000-000000000001', '20000000-0000-4000-8000-000000000009', 1, 'One',
   '{"files":[{"path":"a.txt","content":"a","size":1},{"path":"b/B.txt","content":"b","size":1},{"path":"b/a.txt","content":"x","size":1},{"path":"c.txt","content":"c","size":1}],"createdAt":"2026-01-02T00:00:00.000Z","totalSize":4}',
   false, '00000000-0000-4000-8000-00000000000b', '2026-01-02+00'),
  ('f1000000-0000-4000-8000-000000000002', '20000000-0000-4000-8000-000000000009', 2, NULL,
   '{"files":[{"path":"a.txt","content":"a2","size":2},{"path":"c.txt","content":"c","size":1},{"path":"d.txt","content":"d","size":1}],"createdAt":"2026-01-03T00:00:00.000Z","totalSize":4}',
   true, '00000000-0000-4000-8000-00000000000b', '2026-01-03+00');
INSERT INTO version_bookmarks (project_id, commit_sha) VALUES ('20000000-0000-4000-8000-000000000001', '0d3eae67540f757b89a69b496d8409e8924c8803');
INSERT INTO security_scans (id, project_id, scan_type, status, findings_count, started_at, completed_at, created_at) VALUES
  ('f2000000-0000-4000-8000-000000000001', '20000000-0000-4000-8000-000000000009', 'full', 'completed', 3, '2026-01-02+00', '2026-01-02 00:00:01+00', '2026-01-02+00');
INSERT INTO security_findings (id, scan_id, severity, category, title, file_path, line_number, created_at) VALUES
  ('f3000000-0000-4000-8000-000000000001', 'f2000000-0000-4000-8000-000000000001', 'low', 'secret', 'Low', 'a', 1, '2026-01-02+00'),
  ('f3000000-0000-4000-8000-000000000002', 'f2000000-0000-4000-8000-000000000001', 'critical', 'secret', 'Critical', 'a', 2, '2026-01-02+00'),
  ('f3000000-0000-4000-8000-000000000003', 'f2000000-0000-4000-8000-000000000001', 'high', 'secret', 'High', NULL, NULL, '2026-01-02+00');
INSERT INTO ai_sessions (id, project_id, user_id, mode, copilot_session_id, created_at, updated_at) VALUES
  ('f4000000-0000-4000-8000-000000000001', '20000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-00000000000a', 'chat', 'c-1', '2026-01-02+00', '2026-01-02+00'),
  ('f4000000-0000-4000-8000-000000000002', 'gone', 'nobody', 'chat', NULL, '2026-01-03+00', '2026-01-03+00');
INSERT INTO ai_messages (id, session_id, role, content, encrypted_content, tool_calls, thinking_content, had_tool_calls, display_name, created_at) VALUES
  ('f5000000-0000-4000-8000-000000000001', 'f4000000-0000-4000-8000-000000000001', 'user', 'Use password: hunter2, and postgres://me:secret@db/x', NULL, NULL, NULL, false, 'Ani', '2026-01-04+00'),
  ('f5000000-0000-4000-8000-000000000002', 'f4000000-0000-4000-8000-000000000001', 'assistant', NULL, pgp_sym_encrypt('Hidden AKIAABCDEFGHIJKLMNOP', 'doable-dev-encryption-key'), '[{"name":"run","args":{"token":"x","note":"api_key=abc"}}]', 'token = t', true, NULL, '2026-01-05+00');
INSERT INTO project_runtime (project_id, framework_id, runtime_kind, listen_kind, listen_addr, systemd_unit, state, last_active_at, egress_hosts) VALUES
  ('20000000-0000-4000-8000-000000000001', 'nextjs-app', 'process', 'unix-socket', '/run/shop.sock', 'doable-app@shop.service', 'running', '2026-01-02+00', '{api.example.com}'),
  ('20000000-0000-4000-8000-000000000009', 'vite-react', 'static', NULL, NULL, NULL, 'stopped', NULL, '{}');
INSERT INTO thumbnail_logs (id, project_id, project_name, status, duration_ms, created_at) VALUES
  ('f6000000-0000-4000-8000-000000000001', '20000000-0000-4000-8000-000000000001', 'Old name', 'success', 12, '2026-01-02+00');
INSERT INTO email_queue (id, to_address, subject, html, status, attempts, last_error, template, next_retry_at, created_at, updated_at) VALUES
  ('f7000000-0000-4000-8000-000000000001', 'a@example.com', 'One', '<p>1</p>', 'sent', 1, NULL, 'welcome', '2999-01-01+00', '2026-01-02+00', '2026-01-02+00'),
  ('f7000000-0000-4000-8000-000000000002', 'b@example.com', 'Two', '<p>2</p>', 'failed', 2, 'No', NULL, '2999-01-01+00', '2026-01-03+00', '2026-01-03+00'),
  ('f7000000-0000-4000-8000-000000000003', 'c@example.com', 'Three', '<p>3</p>', 'dead', 5, 'No', NULL, '2999-01-01+00', '2026-01-04+00', '2026-01-04+00'),
  ('f7000000-0000-4000-8000-000000000004', 'd@example.com', 'Four', '<p>4</p>', 'pending', 0, NULL, NULL, '2999-01-01+00', '2026-01-05+00', '2026-01-05+00');
INSERT INTO email_config (id, provider, label, from_address, credentials_encrypted, configured_by, created_at, updated_at) VALUES
  ('f8000000-0000-4000-8000-000000000001', 'smtp', 'Mail', 'Doable <a@example.com>',
   pgp_sym_encrypt('{"host":"127.0.0.1","port":1,"user":"someone@example.com","pass":"short"}', 'doable-dev-encryption-key'),
   '00000000-0000-4000-8000-00000000000d', '2026-01-02+00', '2026-01-02+00');
-- The password is `Rahasia123`. budi also needs a code: of the secret JBSWY3DPEHPK3PXP twice, or `abcde-23456`.
UPDATE users SET password_hash = '$argon2id$v=19$m=1024,t=2,p=1$PPhtX+3n1A8yBRiQVnkWOg$j5UQouL97W8MvQCqG44Z6LesM5ixXRjxWj/B7fCE3+I'
  WHERE email <> 'cici@example.com';
UPDATE user_mfa_factors SET secret_ciphertext = 'EDJBWHfhg+7Fq2r1QQdRQ0WeDHOYSl+Zk9/5yfXp6BSaSFfy5057nQVEGpz8DUkQaIIMQYUaWsMceUIEmw=='
  WHERE user_id = '00000000-0000-4000-8000-00000000000b';
INSERT INTO mfa_recovery_codes (user_id, code_hash) VALUES
  ('00000000-0000-4000-8000-00000000000b', '3f3ca7d0c3da794e94f9b663af89ec93566b1ec3bb117818eacf40187a0e54ab');
INSERT INTO plans (id, project_id, summary, complexity, original_prompt, clarification_answers, created_at) VALUES
  ('plan-1', '20000000-0000-4000-8000-000000000001', 'A shop', 'simple', 'Make a shop', '{"colour":"red"}', '2026-01-02 03:04:05+00');
INSERT INTO plan_steps (id, plan_id, "order", title, description) VALUES ('s1', 'plan-1', 1, 'Begin', 'Do it');
DELETE FROM github_user_tokens;
INSERT INTO github_connections (id, project_id, repo_owner, repo_name, default_branch, sync_status, last_synced_at, created_by, access_token_encrypted) VALUES
  ('f8000000-0000-4000-8000-000000000001', '20000000-0000-4000-8000-000000000001', 'ani', 'shop', 'main', 'synced', '2026-01-02+00', '00000000-0000-4000-8000-00000000000a', pgp_sym_encrypt('gho_ani', 'doable-dev-encryption-key'));
INSERT INTO github_commits (id, connection_id, sha, message, author, branch, direction, created_at)
  SELECT ('f8000000-0000-4000-8000-0000000001' || lpad(n::text, 2, '0'))::uuid, 'f8000000-0000-4000-8000-000000000001', repeat(n::text, 7), 'Commit ' || n, 'Doable', 'main',
    CASE WHEN n = 2 THEN 'pull' ELSE 'push' END, '2026-01-02+00'::timestamptz + n * interval '1 hour' FROM generate_series(1, 3) n;
TRUNCATE oauth_apps, platform_integration_credentials, workspace_enabled_integrations, platform_enabled_integrations;
DELETE FROM integration_connections;
INSERT INTO oauth_apps (id, workspace_id, integration_id, client_id, client_secret_encrypted, extra_config, is_global, created_at) VALUES
  ('f9000000-0000-4000-8000-000000000001', '10000000-0000-4000-8000-000000000001', 'slack', 'slack-1', pgp_sym_encrypt('slack-secret', 'doable-dev-encryption-key'), '{}', false, '2026-01-01+00'),
  ('f9000000-0000-4000-8000-000000000002', NULL, 'notion', 'notion-1', pgp_sym_encrypt('notion-secret', 'doable-dev-encryption-key'), '{"a": 1}', true, '2026-01-01+00'),
  ('f9000000-0000-4000-8000-000000000003', '10000000-0000-4000-8000-000000000002', 'google_sheets', 'sheets-2', pgp_sym_encrypt('x', 'doable-dev-encryption-key'), '{}', false, '2026-01-01+00');
INSERT INTO integration_connections (id, workspace_id, user_id, integration_id, scope, project_id, auth_type, credentials_encrypted, display_name, status, created_at) VALUES
  ('f9000000-0000-4000-8000-000000000011', '10000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-00000000000a', 'openai', 'workspace', NULL, 'secret_text', pgp_sym_encrypt('{"apiKey":"k"}', 'doable-dev-encryption-key'), 'Ours', 'active', '2026-01-01+00'),
  ('f9000000-0000-4000-8000-000000000012', '10000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-00000000000c', 'notion', 'user', NULL, 'oauth2', pgp_sym_encrypt('{"access_token":"t"}', 'doable-dev-encryption-key'), NULL, 'error', '2026-01-01+00'),
  ('f9000000-0000-4000-8000-000000000013', '10000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-00000000000a', 'gone_piece', 'user', NULL, 'secret_text', pgp_sym_encrypt('{}', 'doable-dev-encryption-key'), NULL, 'active', '2026-01-01+00');
INSERT INTO platform_integration_credentials (id, integration_id, auth_type, credentials_encrypted, display_hint, created_by) VALUES
  ('f9000000-0000-4000-8000-000000000021', 'stripe', 'secret_text', pgp_sym_encrypt('{"apiKey":"k"}', 'doable-dev-encryption-key'), '...abcd', '00000000-0000-4000-8000-00000000000d');
