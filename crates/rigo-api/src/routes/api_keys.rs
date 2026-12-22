//! Keys with which a published project uses the connectors of its workspace.

use aws_lc_rs::digest::{SHA256, digest};
use axum::extract::{Path, State};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use uuid::Uuid;

use super::check_project;
use crate::{
    Shared, db,
    http::{Answer, Failure, Json, User, answer, fail},
    params,
};

const MISSING: &str = "Key not found or already revoked";

/// Keys are for members of the workspace, not for guests in a project. A viewer
/// may only list them.
async fn check(app: &Shared, project: &str, user: Uuid, change: bool) -> Result<Uuid, Failure> {
    let project = check_project(project)?;
    const QUERY: &str = "
        SELECT role FROM projects p JOIN workspace_members m ON m.workspace_id = p.workspace_id AND m.user_id = $2
        WHERE p.id = $1 AND p.deleted_at IS NULL";
    match app.db.one(QUERY, params![project, user]).await? {
        None => fail(404, "Project not found"),
        Some(member) if change && member["role"] == "viewer" => fail(403, "Requires member role or higher"),
        Some(_) => Ok(project),
    }
}

/// What a key is limited to, or `null` when it is not.
fn strings(value: &Value) -> Option<Vec<&str>> {
    Some(value.as_array()?.iter().filter_map(Value::as_str).collect())
}

pub async fn list(State(app): State<Shared>, User(user): User, Path(project): Path<String>) -> Answer {
    let project = check(&app, &project, user, false).await?;
    const QUERY: &str = "
        SELECT id, key_prefix, tier, label, allowed_tools, allowed_origins, created_at, last_used_at
        FROM project_api_keys WHERE project_id = $1 AND revoked_at IS NULL ORDER BY created_at DESC";
    answer(200, json!({ "keys": app.db.all(QUERY, params![project]).await? }))
}

pub async fn create(State(app): State<Shared>, User(user): User, Path(project): Path<String>, body: Json) -> Answer {
    let project = check(&app, &project, user, true).await?;
    // Nothing in the body is required.
    let body = body.value().unwrap_or_default();
    let tier = if body["tier"] == "server" { "server" } else { "client" };
    let label = body["label"].as_str();
    let [tools, origins] = ["allowed_tools", "allowed_origins"].map(|name| strings(&body[name]));

    let mut random = [0; 24];
    getrandom::fill(&mut random).map_err(|error| error.to_string())?;
    let key = format!("dpk_{}_{}", &tier[..1], URL_SAFE_NO_PAD.encode(random));
    let prefix = &key[..8];
    // Only the hash is kept.
    let hash = hex::encode(digest(&SHA256, key.as_bytes()));
    const QUERY: &str = "
        INSERT INTO project_api_keys
          (project_id, key_hash, key_prefix, tier, label, created_by, allowed_tools, allowed_origins)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8)";
    let [some_tools, some_origins] = [&tools, &origins].map(|list| list.as_deref().map(db::array));
    app.db.all(QUERY, params![project, hash, prefix, tier, label, user, some_tools, some_origins]).await?;
    let created = json!({
        "key": key,
        "prefix": prefix,
        "tier": tier,
        "label": label,
        "allowed_tools": tools,
        "allowed_origins": origins,
        "message": "Save this key now — it will not be shown again.",
    });
    answer(201, created)
}

pub async fn update(
    State(app): State<Shared>,
    User(user): User,
    Path((project, key)): Path<(String, String)>,
    body: Json,
) -> Answer {
    let project = check(&app, &project, user, true).await?;
    let body = body.value().unwrap_or_default();
    let label = body["label"].as_str();
    // Given, but not a list: no limit any more.
    let given = |name: &str| (body.get(name).is_some(), strings(&body[name]).as_deref().map(db::array));
    let ((set_tools, tools), (set_origins, origins)) = (given("allowed_tools"), given("allowed_origins"));
    if !set_tools && !set_origins && label.is_none() {
        return fail(400, "No fields to update");
    }
    let Ok(key) = key.parse::<Uuid>() else { return fail(404, MISSING) };
    const QUERY: &str = "
        UPDATE project_api_keys SET
          allowed_tools = CASE WHEN $3 THEN $4 ELSE allowed_tools END,
          allowed_origins = CASE WHEN $5 THEN $6 ELSE allowed_origins END,
          label = coalesce($7, label)
        WHERE id = $1 AND project_id = $2 AND revoked_at IS NULL
        RETURNING id, allowed_tools, allowed_origins, label";
    match app.db.one(QUERY, params![key, project, set_tools, tools, set_origins, origins, label]).await? {
        Some(updated) => answer(200, json!({ "updated": updated })),
        None => fail(404, MISSING),
    }
}

pub async fn revoke(
    State(app): State<Shared>,
    User(user): User,
    Path((project, key)): Path<(String, String)>,
) -> Answer {
    let project = check(&app, &project, user, true).await?;
    let Ok(key) = key.parse::<Uuid>() else { return fail(404, MISSING) };
    const QUERY: &str = "
        UPDATE project_api_keys SET revoked_at = now()
        WHERE id = $1 AND project_id = $2 AND revoked_at IS NULL RETURNING id";
    match app.db.one(QUERY, params![key, project]).await? {
        Some(_) => answer(200, json!({ "revoked": true })),
        None => fail(404, MISSING),
    }
}
