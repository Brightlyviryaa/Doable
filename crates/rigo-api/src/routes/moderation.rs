//! Reports about what is in the marketplace, and for admins of the platform what
//! to do about them.

use std::{collections::HashMap, sync::LazyLock};

use axum::extract::{Path, Query, State};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    Shared,
    http::{Answer, Failure, Json, PlatformAdmin, User, answer, data, fail, wrong},
    params,
    zod::{Bool, Schema, count, object, one_of, text},
};

type One = Path<String>;

static REPORT: LazyLock<Schema> = LazyLock::new(|| {
    let reasons = &["spam", "malware", "broken", "inappropriate", "copyright", "other"];
    object([("reason", one_of(reasons)), ("detail", text().max(2000).optional())])
});
static DECISION: LazyLock<Schema> =
    LazyLock::new(|| object([("decision", one_of(&["approve", "reject"])), ("note", text().max(2000).optional())]));
static RESOLVE: LazyLock<Schema> =
    LazyLock::new(|| object([("decision", one_of(&["actioned", "dismissed"]))]));
static NOTE: LazyLock<Schema> = LazyLock::new(|| object([("note", text().max(2000).optional())]));
static VERIFY: LazyLock<Schema> = LazyLock::new(|| object([("verified", Bool)]));

fn page(states: &'static [&'static str]) -> Schema {
    object([
        ("status", one_of(states).optional()),
        ("limit", Schema::Number { whole: true, min: Some(1.0), max: Some(200.0) }.optional()),
        ("offset", count().optional()),
    ])
}

static QUEUE: LazyLock<Schema> = LazyLock::new(|| page(&["pending", "approved", "rejected", "withdrawn"]));
static REPORTS: LazyLock<Schema> = LazyLock::new(|| page(&["open", "reviewing", "actioned", "dismissed"]));

/// The query, whose numbers are text.
pub(super) fn parse(asked: HashMap<String, String>, schema: &Schema) -> Result<Value, Failure> {
    let mut fields = json!({});
    for (name, value) in asked {
        fields[&name] = match name.as_str() {
            // What is not a number stays text, which is refused.
            "limit" | "offset" => match value.trim() {
                "" => 0.into(),
                number => number.parse::<f64>().map_or_else(|_| value.as_str().into(), Value::from),
            },
            _ => value.into(),
        };
    }
    schema.parse(&fields).or_else(|mut issues| {
        for issue in issues.iter_mut().filter(|issue| issue["expected"] == "number") {
            issue["received"] = "nan".into();
            issue["message"] = "Expected number, received nan".into();
        }
        wrong(&issues)
    })
}

fn check_id(id: &str, missing: &str) -> Result<Uuid, Failure> {
    id.parse().or_else(|_| fail(404, missing))
}

const NO_LISTING: &str = "Listing not found";

pub async fn report(State(app): State<Shared>, User(user): User, Path(listing): One, body: Json) -> Answer {
    let body = body.validated(&REPORT)?;
    const QUERY: &str = "
        INSERT INTO marketplace_reports (listing_id, reporter_id, reason, detail)
        SELECT id, $2, $3, $4 FROM marketplace_listings WHERE id = $1
        ON CONFLICT (listing_id, reporter_id, reason) DO UPDATE SET
          detail = excluded.detail, status = 'open', created_at = now()
        RETURNING *";
    let values =
        params![check_id(&listing, NO_LISTING)?, user, body["reason"].as_str(), body["detail"].as_str()];
    match app.db.one(QUERY, values).await? {
        Some(report) => answer(201, json!({ "data": report })),
        None => fail(404, NO_LISTING),
    }
}

async fn read_page(
    app: &Shared,
    asked: &Value,
    usual: &str,
    [rows, total]: [&'static str; 2],
) -> Answer {
    let status = asked["status"].as_str().unwrap_or(usual);
    let [limit, offset] = [("limit", 50), ("offset", 0)].map(|(name, usual)| asked[name].as_i64().unwrap_or(usual));
    let rows = app.db.all(rows, params![status, limit, offset]).await?;
    let total = app.db.one(total, params![status]).await?.unwrap_or_default();
    answer(200, json!({ "data": rows, "total": total["count"] }))
}

pub async fn queue(
    State(app): State<Shared>,
    PlatformAdmin(_): PlatformAdmin,
    Query(asked): Query<HashMap<String, String>>,
) -> Answer {
    const ROWS: &str = "
        SELECT queue.*, listing.title AS listing_title, listing.slug AS listing_slug, u.display_name AS publisher_name
        FROM marketplace_moderation_queue queue JOIN marketplace_listings listing ON listing.id = queue.listing_id
        JOIN users u ON u.id = listing.publisher_id
        WHERE queue.status = $1 ORDER BY queue.submitted_at, queue.id LIMIT $2 OFFSET $3";
    const TOTAL: &str = "SELECT count(*)::int FROM marketplace_moderation_queue WHERE status = $1";
    read_page(&app, &parse(asked, &QUEUE)?, "pending", [ROWS, TOTAL]).await
}

pub async fn decide(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    Path(item): One,
    body: Json,
) -> Answer {
    const MISSING: &str = "Queue item not found";
    let body = body.validated(&DECISION)?;
    // The item, its listing and the log change together.
    const QUERY: &str = "
        WITH item AS (
          UPDATE marketplace_moderation_queue SET status = $2, resolved_at = now(), resolved_by = $3,
            resolution_note = $4
          WHERE id = $1 RETURNING *
        ), listing AS (
          UPDATE marketplace_listings SET status = $5::text, updated_at = now(),
            published_at = CASE WHEN $5::text = 'published' THEN coalesce(published_at, now()) ELSE published_at END
          WHERE id = (SELECT listing_id FROM item)
        ), action AS (
          INSERT INTO marketplace_admin_actions (listing_id, admin_id, action, note)
          SELECT listing_id, $3, $6, $4 FROM item
        )
        SELECT * FROM item";
    let decision = body["decision"].as_str().unwrap_or_default();
    let [queue, listing] = if decision == "approve" { ["approved", "published"] } else { ["rejected"; 2] };
    let values = params![check_id(&item, MISSING)?, queue, me, body["note"].as_str(), listing, decision];
    app.db.one(QUERY, values).await?.map_or_else(|| fail(404, MISSING), data)
}

pub async fn reports(
    State(app): State<Shared>,
    PlatformAdmin(_): PlatformAdmin,
    Query(asked): Query<HashMap<String, String>>,
) -> Answer {
    const ROWS: &str = "
        SELECT report.*, listing.title AS listing_title, listing.slug AS listing_slug, u.display_name AS reporter_name
        FROM marketplace_reports report JOIN marketplace_listings listing ON listing.id = report.listing_id
        JOIN users u ON u.id = report.reporter_id
        WHERE report.status = $1 ORDER BY report.created_at DESC, report.id LIMIT $2 OFFSET $3";
    const TOTAL: &str = "SELECT count(*)::int FROM marketplace_reports WHERE status = $1";
    read_page(&app, &parse(asked, &REPORTS)?, "open", [ROWS, TOTAL]).await
}

pub async fn resolve(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    Path(report): One,
    body: Json,
) -> Answer {
    const MISSING: &str = "Report not found";
    let body = body.validated(&RESOLVE)?;
    const QUERY: &str = "
        UPDATE marketplace_reports SET status = $2, resolved_at = now(), resolved_by = $3 WHERE id = $1 RETURNING *";
    let values = params![check_id(&report, MISSING)?, body["decision"].as_str(), me];
    app.db.one(QUERY, values).await?.map_or_else(|| fail(404, MISSING), data)
}

async fn set_status(app: Shared, me: Uuid, id: String, body: Json, status: &str, action: &str) -> Answer {
    let body = body.validated(&NOTE)?;
    const QUERY: &str = "
        WITH listing AS (
          UPDATE marketplace_listings SET status = $2::text, updated_at = now(),
            published_at = CASE WHEN $2::text = 'published' THEN coalesce(published_at, now()) ELSE published_at END
          WHERE id = $1 RETURNING *
        ), action AS (
          INSERT INTO marketplace_admin_actions (listing_id, admin_id, action, note)
          SELECT id, $3, $4, $5 FROM listing
        )
        SELECT id, environment_id, publisher_id, category_id, title, slug, short_desc, long_desc, tags, version,
          changelog, install_count, avg_rating::text, review_count, status, featured, published_at, created_at,
          updated_at, bundle_format, bundle_size, bundle_sha256, manifest_summary, requires_review_reason
        FROM listing";
    let values = params![check_id(&id, NO_LISTING)?, status, me, action, body["note"].as_str()];
    app.db.one(QUERY, values).await?.map_or_else(|| fail(404, NO_LISTING), data)
}

pub async fn unpublish(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    Path(id): One,
    body: Json,
) -> Answer {
    set_status(app, me, id, body, "unlisted", "unpublish").await
}

pub async fn restore(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    Path(id): One,
    body: Json,
) -> Answer {
    set_status(app, me, id, body, "published", "restore").await
}

pub async fn audit(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, Path(id): One) -> Answer {
    const QUERY: &str = "
        SELECT * FROM marketplace_admin_actions WHERE listing_id = $1 ORDER BY created_at DESC, id";
    data(app.db.all(QUERY, params![check_id(&id, NO_LISTING)?]).await?)
}

pub async fn verify(
    State(app): State<Shared>,
    PlatformAdmin(_): PlatformAdmin,
    Path(user): One,
    body: Json,
) -> Answer {
    let body = body.validated(&VERIFY)?;
    let verified = body["verified"] == true;
    const QUERY: &str = "
        UPDATE users SET is_verified_publisher = $2, verified_publisher_at = CASE WHEN $2 THEN now() END
        WHERE id = $1";
    app.db.all(QUERY, params![check_id(&user, "User not found")?, verified]).await?;
    let action = if verified { "verify_publisher" } else { "unverify_publisher" };
    data(json!({ "userId": user, "verified": verified, "action": action }))
}
