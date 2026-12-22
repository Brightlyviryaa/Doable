import type { ContextMergeStrategy } from "@doable/shared";
// crates/rigo-api reads them too.
import files from "./defaults.json" with { type: "json" };

export interface ContextFileDefinition {
  filename: string;
  displayName: string;
  description: string;
  defaultContent: string;
  /** Lower number = higher priority when building the prompt */
  priority: number;
  /** If true, always include in prompt regardless of mode */
  alwaysInclude: boolean;
  /** How to merge across scopes: replace (narrower wins) or append (union) */
  mergeStrategy: ContextMergeStrategy;
  /** Category for UI grouping */
  category: "core" | "session" | "architecture" | "agents";
}

export const DEFAULT_CONTEXT_FILES = files as ContextFileDefinition[];

export const CONTEXT_FILE_MAP = new Map(
  DEFAULT_CONTEXT_FILES.map((f) => [f.filename, f])
);
