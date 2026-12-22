//! How much Node writes down about its work: for all, and for some for a while.

use std::{collections::HashMap, sync::LazyLock};

use axum::extract::{Path, Query, State};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    Shared,
    audit::Client,
    db::json as stored,
    http::{Answer, Failure, Json, PlatformAdmin, answer, fail},
    params,
    zod::{self, Schema, object, one_of, text},
};

fn level() -> Schema {
    one_of(&["off", "errors-only", "sampled", "full", "debug"])
}

static LEVEL: LazyLock<Schema> =
    LazyLock::new(|| object([("level", level()), ("reason", text().min(1).max(500))]));
static OVERRIDE: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("scope", one_of(&["user", "workspace", "route"])),
        ("scope_value", text().min(1).max(500)),
        ("level", level()),
        ("reason", text().min(1).max(500)),
        // Nobody should forget that they turned it on.
        ("ttl_min", Schema::Number { whole: true, min: Some(1.0), max: Some(240.0) }),
    ])
});

async fn node(app: &Shared, body: Value) -> Result<Value, String> {
    app.gateway.ask("/internal/tracing", &app.internal_secret, &body).await
}

/// Has Node look at what is in the database again.
async fn refresh(app: &Shared) {
    if let Err(why) = node(app, json!({ "do": "refresh" })).await {
        tracing::warn!("the levels of traces are not in use yet: {why}");
    }
}

/// It must not stop what it is about.
async fn record(app: &Shared, admin: Uuid, client: &Client, action: &str, old: Value, new: Value, reason: &str) {
    const QUERY: &str = "
        INSERT INTO tracing_audit_log (actor_id, actor_email, action, old_value, new_value, reason, client_ip)
        SELECT $1, (SELECT email FROM users WHERE id = $1), $2, $3, $4, $5, $6::text::inet";
    let old = (!old.is_null()).then(|| stored(&old));
    let values = params![admin, action, old, stored(&new), reason, client.address.as_deref()];
    if let Err(error) = app.db.all(QUERY, values).await {
        tracing::warn!("could not record {action}: {error:#}");
    }
}

async fn active(app: &Shared) -> Result<Vec<Value>, Failure> {
    const QUERY: &str = "
        SELECT id, scope, scope_value, level, reason, granted_by, granted_at, expires_at FROM tracing_overrides
        WHERE revoked_at IS NULL AND expires_at > now() ORDER BY granted_at DESC";
    Ok(app.db.all(QUERY, &[]).await?)
}

pub async fn level_now(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    let found = node(&app, json!({ "do": "level" })).await?;
    answer(200, json!({ "level": found["level"], "overrides_count": active(&app).await?.len() }))
}

pub async fn set_level(State(app): State<Shared>, PlatformAdmin(me): PlatformAdmin, client: Client, body: Json) -> Answer {
    let body = body.flat(&LEVEL)?;
    let level = &body["level"];
    let old = node(&app, json!({ "do": "level", "level": level })).await?["level"].take();
    let changed = old != *level;
    let action = if changed { "set_global_level" } else { "set_global_level_noop" };
    let reason = body["reason"].as_str().unwrap_or_default();
    record(&app, me, &client, action, json!({ "level": old }), json!({ "level": level }), reason).await;
    answer(200, json!({ "ok": true, "level": level, "changed": changed }))
}

pub async fn overrides(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    answer(200, json!({ "overrides": active(&app).await? }))
}

pub async fn add(State(app): State<Shared>, PlatformAdmin(me): PlatformAdmin, client: Client, body: Json) -> Answer {
    let body = body.flat(&OVERRIDE)?;
    let text = |name: &str| body[name].as_str().unwrap_or_default();
    // Node reads it, so it says whether it can.
    if text("scope") == "route" && node(&app, json!({ "do": "pattern", "pattern": text("scope_value") })).await?["valid"] != true {
        return fail(400, "Invalid regex for route scope");
    }
    const QUERY: &str = "
        INSERT INTO tracing_overrides (scope, scope_value, level, reason, granted_by, expires_at)
        VALUES ($1, $2, $3, $4, $5, now() + $6::int * interval '1 minute') RETURNING id";
    let minutes = body["ttl_min"].as_i64();
    let values = params![text("scope"), text("scope_value"), text("level"), text("reason"), me, minutes];
    let id = app.db.one(QUERY, values).await?.map(|mut row| row["id"].take());
    refresh(&app).await;
    let mut new = json!({
        "id": id, "scope": body["scope"], "scope_value": body["scope_value"], "level": body["level"], "ttl_min": minutes,
    });
    record(&app, me, &client, "add_override", Value::Null, new.clone(), text("reason")).await;
    if let Some(new) = new.as_object_mut() {
        new.shift_insert(0, "ok".into(), true.into());
    }
    answer(201, new)
}

pub async fn revoke(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    client: Client,
    Path(id): Path<String>,
    Query(asked): Query<HashMap<String, String>>,
) -> Answer {
    if !zod::is_uuid(&id) {
        return fail(400, "Invalid override id");
    }
    const FIND: &str = "
        SELECT id, scope, scope_value, level, revoked_at IS NOT NULL AS over FROM tracing_overrides WHERE id = $1";
    let Some(old) = app.db.one(FIND, params![&id]).await? else { return fail(404, "Override not found") };
    if old["over"] == true {
        return answer(200, json!({ "ok": true, "id": id, "already_revoked": true }));
    }
    app.db.all("UPDATE tracing_overrides SET revoked_at = now() WHERE id = $1", params![&id]).await?;
    refresh(&app).await;
    let before = json!({
        "id": old["id"], "scope": old["scope"], "scope_value": old["scope_value"], "level": old["level"],
    });
    let reason = asked.get("reason").map_or("revoked via admin api", String::as_str);
    record(&app, me, &client, "revoke_override", before, json!({ "id": old["id"], "revoked": true }), reason).await;
    answer(200, json!({ "ok": true, "id": id }))
}
