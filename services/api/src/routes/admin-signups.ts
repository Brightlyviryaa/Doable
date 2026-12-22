/**
 * POST /admin/signups/:userId/approve — allows login. The other routes about
 * signups are in crates/rigo-api.
 */
import { Hono } from "hono";
import { sql } from "../db/index.js";
import { authMiddleware, type AuthEnv } from "../middleware/auth.js";
import { platformAdminMiddleware } from "../middleware/platform-admin.js";
import { signupApprovalQueries } from "@doable/db/queries/signup-approval.js";
import { ensureWorkspace } from "./auth/helpers.js";

const signupApproval = signupApprovalQueries(sql);

export const adminSignupRoutes = new Hono<AuthEnv>({ strict: false });

adminSignupRoutes.use("*", authMiddleware);
adminSignupRoutes.use("*", platformAdminMiddleware);

adminSignupRoutes.post("/signups/:userId/approve", async (c) => {
  const userId = c.req.param("userId");
  const user = await signupApproval.setStatus(userId, "approved");
  if (!user) return c.json({ error: "User not found" }, 404);

  // Now that they're approved, make sure their personal workspace exists
  // (we skipped this at signup time for password signups).
  await ensureWorkspace(user.id, user.display_name, user.email).catch(() => { /* non-fatal */ });

  return c.json({ ok: true, user_id: user.id, approval_status: user.approval_status });
});
