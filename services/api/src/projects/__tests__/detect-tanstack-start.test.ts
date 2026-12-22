import { describe, it, before, after } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, mkdirSync, writeFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import {
  detectTanStackStart,
  invalidateTanStackStartCache,
} from "../detect-tanstack-start.js";

// ─── Fixture helpers ─────────────────────────────────────

function makeProject(
  files: Record<string, string>,
): { path: string; cleanup: () => void } {
  const dir = mkdtempSync(join(tmpdir(), "tss-detect-"));
  for (const [rel, content] of Object.entries(files)) {
    const full = join(dir, rel);
    mkdirSync(join(full, ".."), { recursive: true });
    writeFileSync(full, content, "utf-8");
  }
  return { path: dir, cleanup: () => rmSync(dir, { recursive: true, force: true }) };
}

const pkg = (deps: object, devDeps: object = {}) =>
  JSON.stringify({ dependencies: deps, devDependencies: devDeps });

// ─── detectTanStackStart ─────────────────────────────────

describe("detectTanStackStart", () => {
  it("detects via @tanstack/react-start dependency", () => {
    const p = makeProject({ "package.json": pkg({ "@tanstack/react-start": "^1.0.0" }) });
    assert.equal(detectTanStackStart(p.path), true);
    p.cleanup();
  });

  it("detects via @lovable.dev/vite-tanstack-config devDependency", () => {
    const p = makeProject({
      "package.json": pkg({ react: "^19" }, { "@lovable.dev/vite-tanstack-config": "^1.0.0" }),
    });
    assert.equal(detectTanStackStart(p.path), true);
    p.cleanup();
  });

  it("detects via file shape (src/start.tsx + src/routeTree.gen.ts) with no marker deps", () => {
    const p = makeProject({
      "package.json": pkg({ react: "^19", vite: "^5" }),
      "src/start.tsx": "export {}",
      "src/routeTree.gen.ts": "export const routeTree = {}",
    });
    assert.equal(detectTanStackStart(p.path), true);
    p.cleanup();
  });

  it("detects via file shape with root-level routeTree.gen.ts", () => {
    const p = makeProject({
      "package.json": pkg({ react: "^19" }),
      "src/start.ts": "export {}",
      "routeTree.gen.ts": "export const routeTree = {}",
    });
    assert.equal(detectTanStackStart(p.path), true);
    p.cleanup();
  });

  it("returns false for a classic vite-react project (main.tsx, no route tree)", () => {
    const p = makeProject({
      "package.json": pkg({ react: "^19", "react-dom": "^19" }, { vite: "^5" }),
      "src/main.tsx": "createRoot(...)",
      "index.html": '<script type="module" src="/src/main.tsx"></script>',
    });
    assert.equal(detectTanStackStart(p.path), false);
    p.cleanup();
  });

  it("returns false when only start.tsx exists without a route tree", () => {
    const p = makeProject({
      "package.json": pkg({ react: "^19" }),
      "src/start.tsx": "export {}",
    });
    assert.equal(detectTanStackStart(p.path), false);
    p.cleanup();
  });

  it("returns false for a missing/empty project dir (never throws)", () => {
    const p = makeProject({});
    assert.equal(detectTanStackStart(p.path), false);
    p.cleanup();
  });

  it("returns false on invalid package.json with no fallback file shape", () => {
    const p = makeProject({ "package.json": "{ not json" });
    assert.equal(detectTanStackStart(p.path), false);
    p.cleanup();
  });

  it("memoizes and re-evaluates only after cache invalidation", () => {
    const p = makeProject({ "package.json": pkg({ react: "^19" }) });
    assert.equal(detectTanStackStart(p.path), false); // caches false

    // Flip the project to TanStack Start on disk.
    writeFileSync(join(p.path, "package.json"), pkg({ "@tanstack/react-start": "^1" }), "utf-8");
    assert.equal(detectTanStackStart(p.path), false, "stale cache holds until invalidated");

    invalidateTanStackStartCache(p.path);
    assert.equal(detectTanStackStart(p.path), true, "re-detects after invalidation");
    p.cleanup();
  });
});
