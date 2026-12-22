import { sql } from "../db/index.js";
import { setCachedEnabledFrameworks } from "./init.js";

// The admin panel changes them through crates/rigo-api.

const FRAMEWORK_IDS = ["vite-react", "nextjs-app"];

async function getEnabledFrameworksFromDb(): Promise<string[]> {
  const [row] = await sql<{ value: unknown }[]>`
    SELECT value FROM platform_config WHERE key = 'enabled_frameworks'
  `;
  if (row?.value) {
    // Handle both correct jsonb array and legacy double-encoded string
    let parsed = row.value;
    if (typeof parsed === "string") {
      try { parsed = JSON.parse(parsed); } catch { /* ignore */ }
    }
    if (Array.isArray(parsed)) {
      return (parsed as string[]).filter((id) => FRAMEWORK_IDS.includes(id));
    }
  }
  // Fallback to env var. Default ships with only vite-react enabled so
  // fresh installs don't expose Next.js full-stack until the admin
  // explicitly opts in via /admin → DNS / Frameworks. (Next.js standalone
  // mode requires per-project process supervision + the SSR runtime
  // adapters; better to start minimal and let admins flip it on.)
  const env = process.env.DOABLE_ENABLED_FRAMEWORKS ?? "vite-react";
  return env.split(",").map((s) => s.trim()).filter(Boolean);
}

async function refresh(): Promise<void> {
  try {
    setCachedEnabledFrameworks(new Set(await getEnabledFrameworksFromDb()));
  } catch {
    // Table may not exist yet (first run before migration)
  }
}

/** Reads which frameworks are enabled now and again every minute. */
export async function watchEnabledFrameworks(): Promise<void> {
  await refresh();
  setInterval(() => void refresh(), 60_000).unref();
}
