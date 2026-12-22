//! What people did in a project, for its history and the others who are there.

use chrono::Utc;
use rigo_common::db::Error;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{App, db::{iso, json as as_json}, params};

pub async fn record(app: &App, project: &str, user: Uuid, kind: &str, summary: &str) -> Result<(), Error> {
    record_about(app, project, user, kind, summary, Value::Null).await
}

/// With more about it.
pub async fn record_about(
    app: &App,
    project: &str,
    user: Uuid,
    kind: &str,
    summary: &str,
    more: Value,
) -> Result<(), Error> {
    let id = Uuid::new_v4();
    const QUERY: &str = "
        INSERT INTO activity_events (id, project_id, user_id, event_type, summary, metadata)
        VALUES ($1, $2, $3, $4, $5, nullif($6::jsonb, 'null'))";
    app.db.all(QUERY, params![id, project, user, kind, summary, as_json(&more)]).await?;
    let mut event = json!({
        "id": id.to_string(), "projectId": project, "userId": user.to_string(), "displayName": null, "avatarUrl": null,
        "eventType": kind, "summary": summary, "createdAt": iso(Utc::now()),
    });
    if !more.is_null() {
        event["metadata"] = more;
    }
    app.live.tell(project, json!({ "type": "activity:event", "event": event }));
    Ok(())
}
