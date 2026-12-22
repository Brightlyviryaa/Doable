import type { Hono } from "hono";
import { healthRoutes } from "./routes/health.js";
import { previewRoutes } from "./routes/preview-proxy.js";
import { internalRoutes } from "./routes/internal.js";

// Routes that are ported to Rust are not here: see crates/rigo-api/src/routes.
export function mountRoutes(app: Hono): void {
app.route("/health", healthRoutes);
// Preview reverse proxy — forwards /preview/:projectId/* to the Vite dev server.
// Must be before other catch-all routes.
app.route("/", previewRoutes);
// What rigo-api has this program do.
app.route("/internal", internalRoutes);
}
