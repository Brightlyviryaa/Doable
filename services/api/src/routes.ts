import type { Hono } from "hono";
import { healthRoutes } from "./routes/health.js";
import { projectRoutes } from "./routes/projects/speed-audit.js";
import { chatRoutes } from "./routes/chat/index.js";
import { deployRoutes } from "./routes/deploy.js";
import { projectFileRoutes } from "./routes/project-files.js";
import { previewRoutes } from "./routes/preview-proxy.js";
import { internalRoutes } from "./routes/internal.js";
import { buildStreamRoutes } from "./routes/build-stream.js";
import { thumbnailRoutes } from "./routes/thumbnails.js";
import { workspaceSandboxRoutes } from "./routes/workspaces/sandbox.js";
import { adminRoutes } from "./routes/admin.js";
import { tracingControlRouter } from "./admin/tracing-control.js";
import { integrationRoutes } from "./routes/integrations.js";
import { directSaveRoutes } from "./direct-save/index.js";
import artifactsRoutes from "./routes/artifacts.js";
import { geminiProxyRoutes } from "./routes/gemini-proxy.js";

// Routes that are ported to Rust are not here: see crates/rigo-api/src/routes.
export function mountRoutes(app: Hono): void {
// Gemini OpenAI-compat proxy — strips unsupported params from copilot SDK
// requests. Must be early (no auth) since the CLI sends Gemini's API key directly.
app.route("/__gemini-proxy", geminiProxyRoutes);
app.route("/health", healthRoutes);
app.route("/artifacts", artifactsRoutes);
// Preview reverse proxy — forwards /preview/:projectId/* to the Vite dev server.
// Must be before other catch-all routes.
app.route("/", previewRoutes);
// What rigo-api has this program do.
app.route("/internal", internalRoutes);
// Per-project build-event SSE stream (PRD 03 §4.3)
app.route("/", buildStreamRoutes);
// Setting up a project and its preview. Checks who may open a project, also for
// the routes below that begin with /projects/:id. Its files are in crates/rigo-api.
app.route("/", projectFileRoutes);
// Direct save — AST-based visual edit saves (no AI, no auth — filesystem-backed)
app.route("/", directSaveRoutes);
// Chat routes BEFORE project routes (projectRoutes has wildcard auth middleware)
app.route("/", chatRoutes);
app.route("/projects", projectRoutes);
app.route("/workspaces", workspaceSandboxRoutes);
app.route("/deploy", deployRoutes);
app.route("/thumbnails", thumbnailRoutes);
app.route("/admin", adminRoutes);
app.route("/admin/tracing", tracingControlRouter);
app.route("/", integrationRoutes);

}