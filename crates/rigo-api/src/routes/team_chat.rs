//! Messages between the people working on a project.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{check_project, clean_name, open_project, whole_number};
use crate::{
    Shared, db,
    http::{Answer, Failure, Internal, Json, User, answer, data, fail},
    params,
};

type Params = Query<HashMap<String, String>>;

async fn history(app: &Shared, project: &str, query: &Params) -> Answer {
    // 0 is no limit given, as it was.
    let limit = query.get("limit").and_then(|limit| whole_number(limit)).filter(|limit| *limit != 0);
    const QUERY: &str =
        "SELECT * FROM team_messages WHERE project_id = $1 ORDER BY created_at DESC LIMIT $2";
    let mut messages = app.db.all(QUERY, params![project, limit.unwrap_or(50).clamp(1, 200)]).await?;
    messages.reverse();
    data(messages)
}

async fn save(app: &Shared, project: &str, id: &str, user: &str, body: &Value) -> Result<Value, Failure> {
    let Some(content) = body["content"].as_str() else { return fail(400, "content is required") };
    let mentions: Vec<_> = body["mentions"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    const QUERY: &str = "
        INSERT INTO team_messages
          (id, project_id, user_id, display_name, content, message_type, mentions, parent_id)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
        RETURNING *";
    let values = params![
        id,
        project,
        user,
        clean_name(&body["displayName"]),
        content,
        body["messageType"].as_str().unwrap_or("user"),
        db::array(&mentions),
        body["parentId"].as_str(),
    ];
    Ok(app.db.one(QUERY, values).await?.unwrap_or_default())
}

pub async fn list_internal(
    State(app): State<Shared>,
    _: Internal,
    Path(project): Path<String>,
    query: Params,
) -> Answer {
    check_project(&project)?;
    history(&app, &project, &query).await
}

pub async fn create_internal(
    State(app): State<Shared>,
    _: Internal,
    Path(project): Path<String>,
    body: Json,
) -> Answer {
    let body = body.value()?;
    let Some(user) = body["userId"].as_str() else { return fail(400, "userId is required") };
    let id = body["id"].as_str().map_or_else(|| Uuid::new_v4().to_string(), str::to_owned);
    data(save(&app, &project, &id, user, &body).await?)
}

pub async fn list(
    State(app): State<Shared>,
    User(user): User,
    Path(project): Path<String>,
    query: Params,
) -> Answer {
    open_project(&app, &project, user).await?;
    history(&app, &project, &query).await
}

pub async fn create(State(app): State<Shared>, User(user): User, Path(project): Path<String>, body: Json) -> Answer {
    check_project(&project)?;
    let body = body.value()?;
    open_project(&app, &project, user).await?;
    let id = Uuid::new_v4().to_string();
    let message = save(&app, &project, &id, &user.to_string(), &body).await?;
    app.live.tell(
        &project,
        json!({
            "type": "chat:message",
            "message": {
                "id": message["id"],
                "projectId": project,
                "userId": user.to_string(),
                "displayName": message["display_name"],
                "avatarUrl": null,
                "content": message["content"],
                "messageType": message["message_type"],
                "mentions": message["mentions"],
                "parentId": message["parent_id"],
                "createdAt": message["created_at"],
            },
        }),
    );
    answer(201, json!({ "data": message }))
}
