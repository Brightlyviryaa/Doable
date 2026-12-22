import type { NextConfig } from "next";

const basePath = process.env.DOABLE_BASE_PATH && process.env.DOABLE_BASE_PATH !== "/"
  ? process.env.DOABLE_BASE_PATH.replace(/\/$/, "")
  : "";

const nextConfig: NextConfig = { basePath };

export default nextConfig;
