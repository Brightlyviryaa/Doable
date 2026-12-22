//! Comments pinned to a place on a project's page.

use std::{collections::HashMap, sync::LazyLock};

use axum::extract::{Path, Query, State};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{check_project, clean_name, open_project};
use crate::{
    Shared,
    http::{Answer, Failure, Internal, Json, User, answer, data, fail, refuse},
    params,
    zod::{Rule, Schema, is_color, object, self, text, uuid},
};

static CREATE: LazyLock<Schema> = LazyLock::new(|| {
    // The original refused more than 1, while the editor sends up to 100.
    let percent = || Schema::Number { whole: false, min: Some(0.0), max: Some(100.0) };
    object([
        ("xPercent", percent()),
        ("yPercent", percent()),
        ("content", text().trim().min(1).max(4096)),
        ("pagePath", text().trim().max(512).optional()),
        ("selector", text().max(2048).nullish()),
        ("parentId", uuid().nullish()),
        ("displayName", text().max(120).nullish()),
        ("userColor", text().rule(Rule::Pattern(is_color, "Invalid")).nullish()),
        // Only for the internal route.
        ("id", uuid().optional()),
        ("userId", uuid().optional()),
    ])
});

fn parse(body: Json) -> Result<Value, Failure> {
    let Ok(body) = body.value() else { return fail(400, "Invalid JSON body") };
    CREATE.parse(&body).or_else(|issues| refuse(400, json!({ "error": "Invalid input", "issues": issues })))
}

async fn save(app: &Shared, project: &str, id: &str, user: &str, body: &Value) -> Result<Value, Failure> {
    const QUERY: &str = "
        INSERT INTO design_comments
          (id, project_id, user_id, display_name, user_color, x_percent, y_percent, selector, page_path,
           content, parent_id)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
        RETURNING *";
    let values = params![
        id,
        project,
        user,
        clean_name(&body["displayName"]),
        body["userColor"].as_str(),
        body["xPercent"].as_f64(),
        body["yPercent"].as_f64(),
        body["selector"].as_str(),
        body["pagePath"].as_str().unwrap_or("index.html"),
        body["content"].as_str(),
        body["parentId"].as_str(),
    ];
    match app.db.one(QUERY, values).await {
        Ok(comment) => Ok(comment.unwrap_or_default()),
        // Such as a parent that does not exist.
        Err(error) => {
            tracing::warn!("could not save a comment: {error:#}");
            fail(500, "Failed to persist comment")
        }
    }
}

pub async fn create_internal(
    State(app): State<Shared>,
    _: Internal,
    Path(project): Path<String>,
    body: Json,
) -> Answer {
    let body = parse(body)?;
    let Some(user) = body["userId"].as_str() else { return fail(400, "userId is required") };
    let id = body["id"].as_str().map_or_else(|| Uuid::new_v4().to_string(), str::to_owned);
    data(save(&app, &project, &id, user, &body).await?)
}

pub async fn list(
    State(app): State<Shared>,
    User(user): User,
    Path(project): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Answer {
    open_project(&app, &project, user).await?;
    let page = query.get("page").filter(|page| !page.is_empty());
    const QUERY: &str = "
        SELECT * FROM design_comments
        WHERE project_id = $1 AND ($2::text IS NULL OR page_path = $2)
        ORDER BY created_at ASC";
    data(app.db.all(QUERY, params![&project, page]).await?)
}

pub async fn create(State(app): State<Shared>, User(user): User, Path(project): Path<String>, body: Json) -> Answer {
    check_project(&project)?;
    let body = parse(body)?;
    open_project(&app, &project, user).await?;
    let id = Uuid::new_v4().to_string();
    let comment = save(&app, &project, &id, &user.to_string(), &body).await?;
    app.live.tell(
        &project,
        json!({
            "type": "design-comment:added",
            "comment": {
                "id": comment["id"],
                "projectId": project,
                "userId": user.to_string(),
                "displayName": comment["display_name"],
                "userColor": comment["user_color"],
                "xPercent": comment["x_percent"],
                "yPercent": comment["y_percent"],
                "selector": comment["selector"],
                "pagePath": comment["page_path"],
                "content": comment["content"],
                "parentId": comment["parent_id"],
                "resolved": comment["resolved"],
                "createdAt": comment["created_at"],
            },
        }),
    );
    answer(201, json!({ "data": comment }))
}

/// The comment must be in the project of the path, which the user can open.
async fn check_comment(app: &Shared, project: &str, comment: &str, user: Uuid) -> Result<(), Failure> {
    open_project(app, project, user).await?;
    if zod::is_uuid(comment) { Ok(()) } else { fail(404, "Comment not found") }
}

type Target = Path<(String, String)>;

pub async fn resolve(State(app): State<Shared>, User(user): User, Path((project, comment)): Target) -> Answer {
    check_comment(&app, &project, &comment, user).await?;
    const QUERY: &str = "
        UPDATE design_comments
        SET resolved = true, resolved_by = $3, resolved_at = now(), updated_at = now()
        WHERE id = $1 AND project_id = $2
        RETURNING *";
    let Some(updated) = app.db.one(QUERY, params![&comment, &project, user]).await? else {
        return fail(404, "Comment not found");
    };
    let message = json!({
        "type": "design-comment:resolved", "commentId": comment, "resolvedBy": user.to_string(),
    });
    app.live.tell(&project, message);
    data(updated)
}

pub async fn unresolve(State(app): State<Shared>, User(user): User, Path((project, comment)): Target) -> Answer {
    check_comment(&app, &project, &comment, user).await?;
    const QUERY: &str = "
        UPDATE design_comments
        SET resolved = false, resolved_by = NULL, resolved_at = NULL, updated_at = now()
        WHERE id = $1 AND project_id = $2
        RETURNING *";
    let Some(updated) = app.db.one(QUERY, params![&comment, &project]).await? else {
        return fail(404, "Comment not found");
    };
    app.live.tell(&project, json!({ "type": "design-comment:unresolved", "commentId": comment }));
    data(updated)
}

pub async fn remove(State(app): State<Shared>, User(user): User, Path((project, comment)): Target) -> Answer {
    check_comment(&app, &project, &comment, user).await?;
    const QUERY: &str = "DELETE FROM design_comments WHERE id = $1 AND project_id = $2 RETURNING id";
    if app.db.one(QUERY, params![&comment, &project]).await?.is_none() {
        return fail(404, "Comment not found");
    }
    app.live.tell(&project, json!({ "type": "design-comment:deleted", "commentId": comment }));
    answer(200, json!({ "success": true }))
}
