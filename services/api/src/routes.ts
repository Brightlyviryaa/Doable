import type { Hono } from "hono";
import { healthRoutes } from "./routes/health.js";
import { chatRoutes } from "./routes/chat/index.js";
import { projectFileRoutes } from "./routes/project-files.js";
import { previewRoutes } from "./routes/preview-proxy.js";
import { internalRoutes } from "./routes/internal.js";
import { geminiProxyRoutes } from "./routes/gemini-proxy.js";

// Routes that are ported to Rust are not here: see crates/rigo-api/src/routes.
export function mountRoutes(app: Hono): void {
// Gemini OpenAI-compat proxy — strips unsupported params from copilot SDK
// requests. Must be early (no auth) since the CLI sends Gemini's API key directly.
app.route("/__gemini-proxy", geminiProxyRoutes);
app.route("/health", healthRoutes);
// Preview reverse proxy — forwards /preview/:projectId/* to the Vite dev server.
// Must be before other catch-all routes.
app.route("/", previewRoutes);
// What rigo-api has this program do.
app.route("/internal", internalRoutes);
// Checks who may open a project, for the routes below that begin with /projects/:id.
app.route("/", projectFileRoutes);
// Chat routes BEFORE project routes (projectRoutes has wildcard auth middleware)
app.route("/", chatRoutes);
}
