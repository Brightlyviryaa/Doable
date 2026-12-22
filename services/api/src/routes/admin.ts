import { Hono } from "hono";
import type { AuthEnv } from "../middleware/auth.js";
import { adminOpsRoutes } from "./admin-ops.js";

export const adminRoutes = new Hono<AuthEnv>({ strict: false });

adminRoutes.route("/", adminOpsRoutes);
