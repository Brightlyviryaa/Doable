import type { NextConfig } from "next";
import path from "path";

/**
 * Next.js config. Doable threads its preview base path via the
 * DOABLE_BASE_PATH env var; surface it as basePath so links resolve
 * correctly under /preview/{projectId}/. In production the runtime
 * supervisor (PRD 06) hosts this app at the project's root subdomain
 * and DOABLE_BASE_PATH is empty.
 */
const basePath = process.env.DOABLE_BASE_PATH && process.env.DOABLE_BASE_PATH !== "/"
  ? process.env.DOABLE_BASE_PATH.replace(/\/$/, "")
  : "";

const nextConfig: NextConfig = {
  basePath,
  reactStrictMode: true,
  // Standalone output gives the production runtime a self-contained
  // server bundle the supervisor can launch via node .next/standalone/server.js.
  output: "standalone",
  // Prevent file tracing from scanning parent directories (monorepo root).
  outputFileTracingRoot: path.resolve(__dirname),
};

export default nextConfig;
