This project's database is a connected Supabase project, so it MUST NOT use the inbuilt per-app database (`@doable/data`) — records would land in a throwaway PGlite DB instead of the user's Supabase, and their connected Supabase would look empty. Remove the `@doable/data` import and every `db.query`/`db.exec`/`data.migrate`/`data.schema` call from this file, and use the Supabase client instead:

  import { createClient } from "@supabase/supabase-js";
  const url = import.meta.env.VITE_SUPABASE_URL ?? "";
  const key = import.meta.env.VITE_SUPABASE_ANON_KEY ?? "";
  export const supabase = url ? createClient(url, key, { auth: { persistSession: false } }) : null;

Do EVERY read/write through `supabase.from('<table>').select()/insert()/update()/delete()`. Create tables in Supabase with the `run_supabase_migration` tool (run the CREATE TABLE DDL there), NOT `data.migrate`. See framework prompt §0e.
