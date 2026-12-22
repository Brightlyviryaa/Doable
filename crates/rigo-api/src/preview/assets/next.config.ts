import type { NextConfig } from "next";

const basePath = process.env.DOABLE_BASE_PATH && process.env.DOABLE_BASE_PATH !== "/"
  ? process.env.DOABLE_BASE_PATH.replace(/\/$/, "")
  : "";

// "standalone" is what a published project is started from.
const nextConfig: NextConfig = { basePath, output: "standalone", outputFileTracingRoot: __dirname };

export default nextConfig;
