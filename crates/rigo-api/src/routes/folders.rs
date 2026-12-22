//! Folders of projects in a workspace.

use std::{collections::HashMap, sync::LazyLock};

use axum::extract::{Path, Query, State};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    Shared,
    http::{Answer, Failure, Json, User, answer, data, fail},
    params,
    zod::{self, Rule, Schema, count, object, text, uuid},
};

const OTHER_WORKSPACE: &str = "parentId must belong to the same workspace";

fn name(message: Option<&'static str>) -> Schema {
    let kept = text().rule(Rule::Min(1, message));
    Schema::Then(text().min(1).max(100).into(), zod::without_tags, kept.into())
}

static CREATE: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("workspaceId", uuid()),
        ("name", name(Some("Name cannot be empty after sanitization"))),
        ("parentId", uuid().optional()),
        ("position", count().optional()),
    ])
});

static UPDATE: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("name", name(None).optional()),
        ("parentId", uuid().nullish()),
        ("position", count().optional()),
    ])
});

async fn find(app: &Shared, id: &str) -> Result<Option<Value>, Failure> {
    Ok(app.db.one("SELECT * FROM folders WHERE id = $1", params![id]).await?)
}

/// A folder of a workspace the user is not in looks like one that is missing.
async fn find_for(app: &Shared, id: &str, user: Uuid) -> Result<Value, Failure> {
    if zod::is_uuid(id)
        && let Some(folder) = find(app, id).await?
        && let Some(workspace) = folder["workspace_id"].as_str()
        && app.db.member(workspace, user).await?.is_some()
    {
        return Ok(folder);
    }
    fail(404, "Folder not found")
}

async fn check_parent(app: &Shared, parent: &Value, workspace: &Value) -> Result<(), Failure> {
    let Some(parent) = parent.as_str() else { return Ok(()) };
    match find(app, parent).await? {
        Some(parent) if parent["workspace_id"] == *workspace => Ok(()),
        _ => fail(400, OTHER_WORKSPACE),
    }
}

pub async fn list(
    State(app): State<Shared>,
    User(user): User,
    Query(query): Query<HashMap<String, String>>,
) -> Answer {
    let Some(workspace) = query.get("workspaceId").filter(|id| !id.is_empty()) else {
        return fail(400, "workspaceId query parameter is required");
    };
    if !zod::is_uuid(workspace) || app.db.member(workspace, user).await?.is_none() {
        return fail(403, "Not a member of this workspace");
    }
    const QUERY: &str = "SELECT * FROM folders WHERE workspace_id = $1 ORDER BY position ASC, name ASC";
    data(app.db.all(QUERY, params![workspace]).await?)
}

pub async fn create(State(app): State<Shared>, User(user): User, body: Json) -> Answer {
    let mut body = body.fields(&CREATE)?;
    // Postgres answers in lowercase.
    let workspace = body["workspaceId"].as_str().unwrap_or_default().to_lowercase();
    body["workspaceId"] = workspace.clone().into();
    if app.db.member(&workspace, user).await?.is_none() {
        return fail(403, "Not a member of this workspace");
    }
    check_parent(&app, &body["parentId"], &body["workspaceId"]).await?;
    const QUERY: &str =
        "INSERT INTO folders (workspace_id, name, parent_id, position) VALUES ($1, $2, $3, $4) RETURNING *";
    let position = body["position"].as_i64().unwrap_or(0);
    let folder =
        app.db.one(QUERY, params![workspace, body["name"].as_str(), body["parentId"].as_str(), position]).await?;
    answer(201, json!({ "data": folder }))
}

pub async fn read(State(app): State<Shared>, User(user): User, Path(id): Path<String>) -> Answer {
    let mut folder = find_for(&app, &id, user).await?;
    const QUERY: &str = "SELECT * FROM folders WHERE parent_id = $1 ORDER BY position ASC, name ASC";
    folder["children"] = app.db.all(QUERY, params![&id]).await?.into();
    data(folder)
}

pub async fn update(State(app): State<Shared>, User(user): User, Path(id): Path<String>, body: Json) -> Answer {
    let folder = find_for(&app, &id, user).await?;
    let body = body.fields(&UPDATE)?;
    let parent = body.get("parentId");
    if parent.is_some_and(|parent| parent.as_str().is_some_and(|parent| folder["id"] == parent.to_lowercase())) {
        return fail(400, "A folder cannot be its own parent");
    }
    if let Some(parent) = parent {
        check_parent(&app, parent, &folder["workspace_id"]).await?;
        // Otherwise the folders in between would vanish from the list.
        const INSIDE: &str = "
            WITH RECURSIVE above AS (
              SELECT id, parent_id FROM folders WHERE id = $1
              UNION
              SELECT folders.id, folders.parent_id FROM folders JOIN above ON folders.id = above.parent_id
            )
            SELECT 1 AS inside FROM above WHERE id = $2";
        if let Some(parent) = parent.as_str()
            && app.db.one(INSIDE, params![parent, &id]).await?.is_some()
        {
            return fail(400, "A folder cannot be moved into itself");
        }
    }
    const QUERY: &str = "
        UPDATE folders SET
          name = coalesce($2, name),
          parent_id = CASE WHEN $3 THEN $4 ELSE parent_id END,
          position = coalesce($5, position)
        WHERE id = $1 RETURNING *";
    let values = params![
        &id,
        body["name"].as_str(),
        parent.is_some(),
        body["parentId"].as_str(),
        body["position"].as_i64(),
    ];
    match app.db.one(QUERY, values).await? {
        Some(folder) => data(folder),
        None => fail(404, "Folder not found"),
    }
}

pub async fn remove(State(app): State<Shared>, User(user): User, Path(id): Path<String>) -> Answer {
    let folder = find_for(&app, &id, user).await?;
    if app.db.one("DELETE FROM folders WHERE id = $1 RETURNING id", params![&id]).await?.is_none() {
        return fail(404, "Folder not found");
    }
    data(json!({ "id": folder["id"], "deleted": true }))
}
