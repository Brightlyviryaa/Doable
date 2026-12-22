-- These were saved as text with JSON in it. Whoever read them found nothing, so
-- that a project's limits and list of models had no effect.
UPDATE projects SET connector_settings = (connector_settings #>> '{}')::jsonb
  WHERE jsonb_typeof(connector_settings) = 'string';
UPDATE project_ai_settings SET model_allowlist = (model_allowlist #>> '{}')::jsonb
  WHERE jsonb_typeof(model_allowlist) = 'string';
UPDATE project_ai_settings SET model_allowlist = NULL WHERE jsonb_typeof(model_allowlist) = 'null';
