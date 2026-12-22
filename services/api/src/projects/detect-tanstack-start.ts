/**
 * Deterministic TanStack Start detection + bootstrap-hijack guard.
 *
 * Lovable exports two flavours of Vite project: classic Vite + React (CSR,
 * `src/main.tsx` + `createRoot`) and TanStack Start (a native bootstrap
 * `src/start.tsx` + file-based routing under `src/routes/`). Doable runs a
 * CLEAN TanStack Start project correctly with NO special handling — it spawns
 * the exact same `vite --config vite.config.platform.mjs` as vite-react, and
 * TanStack's dev middleware serves the client entry. (Proven live:
 * `24d15619` renders via its native `start.tsx`.)
 *
 * The ONLY thing that blanks an imported TanStack Start app is the AI
 * "analyze/migrate" step rewriting the native bootstrap into a CSR
 * `src/main.tsx` + repointed `index.html`. Under the TanStack dev middleware
 * the `@vitejs/plugin-react` Fast-Refresh preamble is never injected into the
 * served HTML, so the CSR entry throws "can't detect preamble" at the first
 * component and the preview goes blank.
 *
 * This module detects TanStack Start from disk — it deliberately does NOT
 * change `projects.framework_id`, so the proven vite runtime and the framework
 * registry are untouched (a `framework_id` the registry can't resolve would
 * make `defaultRegistry.getAdapter` throw and break the spawn entirely). 
 * `ai/project-files.ts:writeProjectFile` uses it to refuse such writes.
 * rigo-api tells the AI about it (crates/rigo-api/src/turn/told.rs).
 *
 * See ~/doableinfo/LOVABLE_IMPORT_FIX_PLAN.md (Stories 1 + 3) and
 * SESSION_LOG_LOVABLE_IMPORT.md §6 for the full root-cause analysis.
 */
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

/** Dependency names that uniquely identify a Lovable TanStack Start export. */
const TANSTACK_DEP_MARKERS = [
  "@tanstack/react-start",
  "@lovable.dev/vite-tanstack-config",
];

/**
 * Cache keyed by absolute projectPath. A project's framework shape does not
 * change at runtime, so detection is memoized to keep `writeProjectFile`
 * (called many times during a build) off the disk. Invalidated on (re-)import
 * via `invalidateTanStackStartCache` so a fresh clone re-detects.
 */
const detectionCache = new Map<string, boolean>();

/** Drop the cached detection for a project — call after a clone/import. */
export function invalidateTanStackStartCache(projectPath: string): void {
  detectionCache.delete(projectPath);
}

/**
 * True iff `projectPath` is a TanStack Start project. Deterministic, disk-only,
 * never throws — any read/parse error degrades to `false` (treat as a normal
 * vite-react project, i.e. apply no special handling).
 */
export function detectTanStackStart(projectPath: string): boolean {
  const cached = detectionCache.get(projectPath);
  if (cached !== undefined) return cached;
  const result = computeDetectTanStackStart(projectPath);
  detectionCache.set(projectPath, result);
  return result;
}

function computeDetectTanStackStart(projectPath: string): boolean {
  // Signal 1 (strongest): dependency markers in package.json (deps OR devDeps).
  try {
    const pkgRaw = readFileSync(join(projectPath, "package.json"), "utf-8");
    const pkg = JSON.parse(pkgRaw) as {
      dependencies?: Record<string, string>;
      devDependencies?: Record<string, string>;
    };
    const allDeps = {
      ...(pkg.dependencies ?? {}),
      ...(pkg.devDependencies ?? {}),
    };
    if (TANSTACK_DEP_MARKERS.some((m) => m in allDeps)) return true;
  } catch {
    // No / invalid package.json — fall through to the file-shape signal.
  }

  // Signal 2: native bootstrap entry + generated route tree both present.
  const hasStart =
    existsSync(join(projectPath, "src", "start.tsx")) ||
    existsSync(join(projectPath, "src", "start.ts"));
  const hasRouteTree =
    existsSync(join(projectPath, "routeTree.gen.ts")) ||
    existsSync(join(projectPath, "src", "routeTree.gen.ts"));
  return hasStart && hasRouteTree;
}
