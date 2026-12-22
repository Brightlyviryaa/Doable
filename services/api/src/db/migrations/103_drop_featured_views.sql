-- The API reads what is featured from the tables themselves, so nothing needs
-- to refresh these every few minutes any more.
DROP MATERIALIZED VIEW IF EXISTS mv_marketplace_featured;
DROP MATERIALIZED VIEW IF EXISTS mv_discover_featured;
DROP FUNCTION IF EXISTS refresh_marketplace_featured();
DROP FUNCTION IF EXISTS refresh_discover_featured();
