/**
 * Names of the MCP connectors that every workspace has. crates/rigo-api adds
 * them, in src/newcomers.rs.
 */
export const BUILTIN_CONNECTOR_NAMES: ReadonlySet<string> = new Set([
  "Presentation Builder",
  "Spreadsheet Builder",
  "Markdown Builder",
  "PDF Builder",
  "NotebookLM",
]);
