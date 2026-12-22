//! What a user is told about in a workspace.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use serde_json::{Value, json};
use uuid::Uuid;

use super::whole_number;
use crate::{
    Shared,
    http::{Answer, Failure, User, answer, data, empty, fail},
    params, zod,
};

type Params = Query<HashMap<String, String>>;

async fn workspace<'a>(app: &Shared, query: &'a Params, user: Uuid) -> Result<&'a str, Failure> {
    let Some(workspace) = query.get("workspaceId").filter(|id| !id.is_empty()) else {
        return fail(400, "workspaceId query parameter is required");
    };
    if !zod::is_uuid(workspace) {
        return fail(400, "workspaceId must be a valid UUID");
    }
    if app.db.member(workspace, user).await?.is_none() {
        return fail(403, "Not a member of this workspace");
    }
    Ok(workspace)
}

pub async fn list(State(app): State<Shared>, User(user): User, query: Params) -> Answer {
    let workspace = workspace(&app, &query, user).await?;
    let limit = query.get("limit").and_then(|limit| whole_number(limit)).map_or(50, |limit| limit.clamp(1, 200));
    let unread = matches!(query.get("unreadOnly").map(String::as_str), Some("true" | "1"));
    const QUERY: &str = r#"
        SELECT id, kind, title, body, link, is_read AS "isRead", created_at AS "createdAt"
        FROM notifications
        WHERE user_id = $1 AND workspace_id = $2 AND NOT ($3 AND is_read)
        ORDER BY created_at DESC
        LIMIT $4"#;
    data(app.db.all(QUERY, params![user, workspace, unread, limit]).await?)
}

pub async fn unread(State(app): State<Shared>, User(user): User, query: Params) -> Answer {
    let workspace = workspace(&app, &query, user).await?;
    const QUERY: &str = "
        SELECT count(*)::int AS count FROM notifications
        WHERE user_id = $1 AND workspace_id = $2 AND is_read = false";
    let row = app.db.one(QUERY, params![user, workspace]).await?.unwrap_or(Value::Null);
    answer(200, json!({ "count": row["count"].as_i64().unwrap_or(0) }))
}

pub async fn read_all(State(app): State<Shared>, User(user): User, query: Params) -> Answer {
    let workspace = workspace(&app, &query, user).await?;
    const QUERY: &str = "
        UPDATE notifications SET is_read = true
        WHERE user_id = $1 AND workspace_id = $2 AND is_read = false";
    app.db.all(QUERY, params![user, workspace]).await?;
    empty()
}

pub async fn read(State(app): State<Shared>, User(user): User, Path(id): Path<String>) -> Answer {
    if !zod::is_uuid(&id) {
        return fail(400, "id must be a valid UUID");
    }
    const QUERY: &str = "UPDATE notifications SET is_read = true WHERE id = $1 AND user_id = $2 RETURNING id";
    match app.db.one(QUERY, params![&id, user]).await? {
        Some(_) => empty(),
        None => fail(404, "Notification not found"),
    }
}
