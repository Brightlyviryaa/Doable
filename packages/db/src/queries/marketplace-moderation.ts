import type postgres from "postgres";

/**
 * Moderation surface for the marketplace. Three streams live here:
 *
 *  - queue items (one per listing/version awaiting review)
 *  - user reports (community-filed concerns about a listing)
 *  - admin action log (append-only audit trail)
 *
 * Pattern-wise we mirror the rest of the marketplace queries module so
 * that consumers can `marketplaceQueries(sql)` and get everything.
 */

export type ModerationStatus = "pending" | "approved" | "rejected" | "withdrawn";
export type ReportReason = "spam" | "malware" | "broken" | "inappropriate" | "copyright" | "other";
export type ReportStatus = "open" | "reviewing" | "actioned" | "dismissed";
export type AdminAction =
  | "approve"
  | "reject"
  | "unpublish"
  | "restore"
  | "verify_publisher"
  | "unverify_publisher";

export interface ModerationQueueRow {
  id: string;
  listing_id: string;
  version: string;
  reason: string;
  manifest_summary: Record<string, unknown> | null;
  status: ModerationStatus;
  submitted_by: string;
  submitted_at: Date;
  resolved_at: Date | null;
  resolved_by: string | null;
  resolution_note: string | null;
}

export interface ModerationQueueRowEnriched extends ModerationQueueRow {
  listing_title: string;
  listing_slug: string;
  publisher_name: string;
}

export interface MarketplaceReportRow {
  id: string;
  listing_id: string;
  reporter_id: string;
  reason: ReportReason;
  detail: string | null;
  status: ReportStatus;
  created_at: Date;
  resolved_at: Date | null;
  resolved_by: string | null;
}

export interface MarketplaceReportRowEnriched extends MarketplaceReportRow {
  listing_title: string;
  listing_slug: string;
  reporter_name: string;
}

export interface AdminActionRow {
  id: string;
  listing_id: string;
  admin_id: string;
  action: AdminAction;
  note: string | null;
  created_at: Date;
}

export function marketplaceModerationQueries(sql: postgres.Sql) {
  return {
    // ── Queue ──

    async enqueueReview(data: {
      listingId: string;
      version: string;
      reason: string;
      manifestSummary?: Record<string, unknown>;
      submittedBy: string;
    }): Promise<ModerationQueueRow> {
      const [row] = await sql<ModerationQueueRow[]>`
        INSERT INTO marketplace_moderation_queue
          (listing_id, version, reason, manifest_summary, submitted_by)
        VALUES (
          ${data.listingId},
          ${data.version},
          ${data.reason},
          ${data.manifestSummary ? sql.json(data.manifestSummary as unknown as postgres.JSONValue) : null},
          ${data.submittedBy}
        )
        ON CONFLICT (listing_id, version) DO UPDATE SET
          reason = excluded.reason,
          manifest_summary = excluded.manifest_summary,
          status = 'pending',
          submitted_by = excluded.submitted_by,
          submitted_at = now(),
          resolved_at = NULL,
          resolved_by = NULL,
          resolution_note = NULL
        RETURNING *
      `;
      return row!;
    },

    // ── Reports ──

    // ── Admin actions / audit log ──

    async logAdminAction(data: {
      listingId: string;
      adminId: string;
      action: AdminAction;
      note?: string;
    }): Promise<AdminActionRow> {
      const [row] = await sql<AdminActionRow[]>`
        INSERT INTO marketplace_admin_actions (listing_id, admin_id, action, note)
        VALUES (${data.listingId}, ${data.adminId}, ${data.action}, ${data.note ?? null})
        RETURNING *
      `;
      return row!;
    },

    // ── Verified publisher ──
  };
}
