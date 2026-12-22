//! What people did in a project, for its history and the others who are there.

use chrono::Utc;
use rigo_common::db::Error;
use serde_json::json;
use uuid::Uuid;

use crate::{App, db::iso, params};

pub async fn record(app: &App, project: &str, user: Uuid, kind: &str, summary: &str) -> Result<(), Error> {
    let id = Uuid::new_v4();
    const QUERY: &str =
        "INSERT INTO activity_events (id, project_id, user_id, event_type, summary) VALUES ($1, $2, $3, $4, $5)";
    app.db.all(QUERY, params![id, project, user, kind, summary]).await?;
    let event = json!({
        "id": id.to_string(), "projectId": project, "userId": user.to_string(), "displayName": null, "avatarUrl": null,
        "eventType": kind, "summary": summary, "createdAt": iso(Utc::now()),
    });
    app.live.tell(project, json!({ "type": "activity:event", "event": event }));
    Ok(())
}
