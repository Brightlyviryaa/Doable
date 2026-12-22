import { Hono } from "hono";
import type { AuthEnv } from "../middleware/auth.js";
import { adminDnsRoutes } from "./admin-dns.js";
import { adminAiRoutes } from "./admin-ai.js";
import { adminOpsRoutes } from "./admin-ops.js";
import { adminEmailRoutes } from "./admin-email.js";

export const adminRoutes = new Hono<AuthEnv>({ strict: false });

adminRoutes.route("/", adminDnsRoutes);
adminRoutes.route("/", adminAiRoutes);
adminRoutes.route("/", adminOpsRoutes);
adminRoutes.route("/email", adminEmailRoutes);
