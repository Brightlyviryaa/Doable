//! What a workspace wants removed from its logs.

use std::sync::LazyLock;

use axum::extract::{Path, State};
use serde_json::json;
use uuid::Uuid;

use super::whole_number;
use crate::{
    Shared, db,
    http::{Answer, Failure, Json, User, answer, data, fail, refuse},
    params,
    zod::{self, Any, Bool, Schema, object, text},
};

static DENY: LazyLock<Schema> = LazyLock::new(|| object([("pattern", text().min(1)), ("token", text().min(1))]));
static DROP: LazyLock<Schema> = LazyLock::new(|| object([("pattern", text().min(1))]));

static CREATE: LazyLock<Schema> = LazyLock::new(|| {
    let deny = object([("pattern", text().min(1)), ("token", text().min(1))]);
    let drop = object([("pattern", text().min(1))]);
    Schema::Tagged(
        "filter_id",
        vec![("deny-pattern", object([("config", deny)])), ("drop-pattern", object([("config", drop)]))],
    )
});

static UPDATE: LazyLock<Schema> =
    LazyLock::new(|| object([("enabled", Bool.optional()), ("config", Any.optional())]));

async fn check_member(app: &Shared, workspace: &str, user: Uuid) -> Result<(), Failure> {
    if zod::is_uuid(workspace) && app.db.member(workspace, user).await?.is_some() {
        return Ok(());
    }
    fail(403, "Not a member of this workspace")
}

fn number(id: &str) -> Result<i64, Failure> {
    whole_number(id).map_or_else(|| fail(400, "Invalid id"), Ok)
}

pub async fn list(State(app): State<Shared>, User(user): User, Path(workspace): Path<String>) -> Answer {
    check_member(&app, &workspace, user).await?;
    const QUERY: &str = "
        SELECT workspace_id, id, filter_id, config, enabled, created_at
        FROM workspace_log_filters WHERE workspace_id = $1 ORDER BY id ASC";
    data(app.db.all(QUERY, params![&workspace]).await?)
}

pub async fn create(
    State(app): State<Shared>,
    User(user): User,
    Path(workspace): Path<String>,
    body: Json,
) -> Answer {
    let body = body.validated(&CREATE)?;
    check_member(&app, &workspace, user).await?;
    const QUERY: &str = "
        INSERT INTO workspace_log_filters (workspace_id, filter_id, config) VALUES ($1, $2, $3)
        RETURNING workspace_id, id, filter_id, config, enabled, created_at";
    let values = params![&workspace, body["filter_id"].as_str(), db::json(&body["config"])];
    answer(201, json!({ "data": app.db.one(QUERY, values).await? }))
}

pub async fn update(
    State(app): State<Shared>,
    User(user): User,
    Path((workspace, id)): Path<(String, String)>,
    body: Json,
) -> Answer {
    let body = body.validated(&UPDATE)?;
    let id = number(&id)?;
    check_member(&app, &workspace, user).await?;
    const FIND: &str = "SELECT filter_id FROM workspace_log_filters WHERE workspace_id = $1 AND id = $2";
    let Some(existing) = app.db.one(FIND, params![&workspace, id]).await? else {
        return fail(404, "Not found");
    };
    let config = match body.get("config") {
        Some(config) => {
            let schema = if existing["filter_id"] == "deny-pattern" { &DENY } else { &DROP };
            let config = schema.parse(config);
            Some(config.or_else(|issues| refuse(400, json!({ "error": "Invalid config", "issues": issues })))?)
        }
        None => None,
    };
    const QUERY: &str = "
        UPDATE workspace_log_filters
        SET enabled = coalesce($3, enabled), config = coalesce($4, config)
        WHERE workspace_id = $1 AND id = $2
        RETURNING workspace_id, id, filter_id, config, enabled, created_at";
    let values = params![&workspace, id, body["enabled"].as_bool(), config.as_ref().map(db::json)];
    data(app.db.one(QUERY, values).await?.unwrap_or_default())
}

pub async fn remove(
    State(app): State<Shared>,
    User(user): User,
    Path((workspace, id)): Path<(String, String)>,
) -> Answer {
    let id = number(&id)?;
    check_member(&app, &workspace, user).await?;
    const QUERY: &str = "DELETE FROM workspace_log_filters WHERE workspace_id = $1 AND id = $2 RETURNING id";
    match app.db.one(QUERY, params![&workspace, id]).await? {
        Some(_) => answer(200, json!({ "ok": true })),
        None => fail(404, "Not found"),
    }
}
