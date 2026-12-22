-- These were saved as text with JSON in it, so that nobody found, for example,
-- which project of Supabase is connected.
UPDATE integration_connections SET metadata = (metadata #>> '{}')::jsonb WHERE jsonb_typeof(metadata) = 'string';
UPDATE oauth_apps SET extra_config = (extra_config #>> '{}')::jsonb WHERE jsonb_typeof(extra_config) = 'string';
