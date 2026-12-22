import { Hono } from "hono";
import type { AuthEnv } from "../middleware/auth.js";
import { adminDnsRoutes } from "./admin-dns.js";
import { adminOpsRoutes } from "./admin-ops.js";

export const adminRoutes = new Hono<AuthEnv>({ strict: false });

adminRoutes.route("/", adminDnsRoutes);
adminRoutes.route("/", adminOpsRoutes);
