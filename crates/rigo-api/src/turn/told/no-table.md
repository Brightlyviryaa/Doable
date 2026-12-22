This file queries the Supabase table(s) {{tables}} via `.from(...)`, but your connected Supabase project does NOT have them yet — so every query would 404 ("relation does not exist") and no data could be read or stored.

⛔ SCHEMA FIRST (§0e): call `run_supabase_migration` with the full `CREATE TABLE IF NOT EXISTS <name> (...)` DDL (plus any RLS policy) for {{tables}} BEFORE writing code that queries them, then write this file again. {{known}}
