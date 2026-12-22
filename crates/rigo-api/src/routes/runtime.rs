//! The server of a published project, for those who work on it.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    admin_projects::{error_of, measure, system},
    check_member,
    projects::find,
    whole_number,
};
use crate::{
    Shared,
    http::{Answer, Failure, Json, User, answer, data, fail, refuse},
    limits::{MAX_HOSTS, MAX_INSTANCES},
    params,
};

type One = Path<String>;

/// The id of the project, which the user may see or change.
async fn check(app: &Shared, id: &str, user: Uuid, change: bool) -> Result<String, Failure> {
    let found = find(app, id, user).await?;
    if change && !found.can_edit() {
        return fail(403, "You can only view this project");
    }
    Ok(found.project["id"].as_str().unwrap_or_default().to_owned())
}

pub async fn read(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    let id = check(&app, &id, user, false).await?;
    const QUERY: &str = "
        SELECT project_id, framework_id, runtime_kind, listen_kind, listen_addr, systemd_unit, state, last_active_at,
          last_started_at, fail_count, needs_restart, created_at, updated_at
        FROM project_runtime WHERE project_id = $1";
    let runtime = app.db.one(QUERY, params![&id]).await?;
    // Somebody is looking at it, so it is not idle.
    if runtime.as_ref().is_some_and(|runtime| runtime["state"] == "running") {
        app.db.all("UPDATE project_runtime SET last_active_at = now() WHERE project_id = $1", params![id]).await?;
    }
    data(runtime)
}

async fn unit(app: &Shared, id: &str) -> Result<Option<(String, bool)>, Failure> {
    const QUERY: &str = "SELECT systemd_unit, runtime_kind FROM project_runtime WHERE project_id = $1";
    let row = app.db.one(QUERY, params![id]).await?.unwrap_or_default();
    let unit = row["systemd_unit"].as_str().filter(|unit| !unit.is_empty());
    Ok(unit.map(|unit| (unit.to_owned(), row["runtime_kind"] == "process")))
}

pub async fn metrics(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    let id = check(&app, &id, user, false).await?;
    const QUERY: &str = "
        SELECT p.slug FROM project_runtime r JOIN projects p ON p.id = r.project_id WHERE r.project_id = $1";
    let row = app.db.one(QUERY, params![id]).await?;
    let Some(name) = row.as_ref().and_then(|row| row["slug"].as_str()) else { return data(unknown()) };
    data(measure(&[name.to_owned()]).await.pop())
}

fn unknown() -> Value {
    json!({ "state": "unknown", "uptimeMs": null, "memoryBytes": null, "cpuPct": null, "source": "none" })
}

pub async fn restart(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    let id = check(&app, &id, user, true).await?;
    let Some((unit, process)) = unit(&app, &id).await? else {
        return fail(404, "no runtime registered for this project");
    };
    if !process {
        return fail(400, "static runtime cannot be restarted");
    }
    // It may have failed too often to be started again.
    if let Err(error) = error_of(system("systemctl", &["reset-failed", "--", &unit]).await) {
        tracing::debug!("cannot forget that {unit} failed: {error}");
    }
    if let Err(error) = error_of(system("systemctl", &["restart", "--", &unit]).await) {
        return refuse(500, json!({ "ok": false, "reason": format!("systemctl restart failed: {error}") }));
    }
    const QUERY: &str = "
        UPDATE project_runtime SET state = 'starting', last_started_at = now(), updated_at = now()
        WHERE project_id = $1";
    app.db.all(QUERY, params![id]).await?;
    answer(200, json!({ "ok": true }))
}

/// Which hosts the server may reach.
pub async fn egress(State(app): State<Shared>, User(user): User, Path(id): One, body: Json) -> Answer {
    let id = check(&app, &id, user, true).await?;
    let Ok(body) = body.value() else { return fail(400, "invalid json body") };
    let Some(hosts) = body["hosts"].as_array().filter(|hosts| hosts.len() <= MAX_HOSTS) else {
        return fail(400, "hosts must be an array of strings");
    };
    let is_host = |host: &str| {
        let inside = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-');
        !host.is_empty() && host.len() <= 255 && host.chars().all(inside)
    };
    if let Some(wrong) = hosts.iter().find(|host| !host.as_str().is_some_and(is_host)) {
        let wrong = wrong.as_str().map_or_else(|| wrong.to_string(), str::to_owned);
        return fail(400, &format!("invalid host: {}", wrong.chars().take(64).collect::<String>()));
    }
    const QUERY: &str = "
        INSERT INTO project_runtime (project_id, framework_id, runtime_kind, egress_hosts, state)
        VALUES ($1, 'unknown', 'process', ARRAY(SELECT jsonb_array_elements_text($2::jsonb)), 'stopped')
        ON CONFLICT (project_id) DO UPDATE SET egress_hosts = EXCLUDED.egress_hosts, updated_at = now()";
    app.db.all(QUERY, params![id, crate::db::json(&body["hosts"])]).await?;
    answer(200, json!({ "ok": true }))
}

pub async fn logs(
    State(app): State<Shared>,
    User(user): User,
    Path(id): One,
    Query(asked): Query<HashMap<String, String>>,
) -> Answer {
    let id = check(&app, &id, user, false).await?;
    let Some((unit, _)) = unit(&app, &id).await? else {
        return answer(200, json!({ "data": [], "reason": "no runtime registered" }));
    };
    let lines = asked.get("lines").and_then(|lines| whole_number(lines)).unwrap_or(200).clamp(1, 1000).to_string();
    let args = ["-u", &unit, "-n", &lines, "--no-pager", "-o", "short-iso"];
    match error_of(system("journalctl", &args).await) {
        Ok(text) => data(text.lines().filter(|line| !line.is_empty()).collect::<Vec<_>>()),
        Err(error) => answer(200, json!({ "data": [], "reason": format!("journalctl failed: {error}") })),
    }
}

/// What runs in a workspace. Projects that are only files have no server to measure.
pub async fn instances(State(app): State<Shared>, User(user): User, Path(workspace): One) -> Answer {
    check_member(&app, &workspace, user).await?;
    const QUERY: &str = r#"
        SELECT p.id AS "projectId", p.name AS "projectName", p.slug AS "projectSlug",
          coalesce(r.state, 'running') AS "dbState", coalesce(r.fail_count, 0) AS "failCount",
          coalesce(r.last_active_at, d.completed_at, d.created_at) AS "lastActiveAt",
          r.project_id IS NOT NULL AS has_runtime
        FROM projects p LEFT JOIN project_runtime r ON r.project_id = p.id
        LEFT JOIN LATERAL (
          SELECT completed_at, created_at FROM deployments WHERE project_id = p.id AND status = 'live'
          ORDER BY created_at DESC LIMIT 1
        ) d ON true
        WHERE p.workspace_id = $1 AND p.deleted_at IS NULL AND (r.project_id IS NOT NULL OR d.created_at IS NOT NULL)
        ORDER BY p.name, p.id LIMIT $2"#;
    let mut projects = app.db.all(QUERY, params![workspace, MAX_INSTANCES]).await?;
    let runs = |project: &Value| project["has_runtime"] == true;
    let names: Vec<_> = projects
        .iter()
        .filter(|project| runs(project))
        .map(|project| project["projectSlug"].as_str().unwrap_or_default().to_owned())
        .collect();
    let mut measured = measure(&names).await.into_iter();
    for project in &mut projects {
        let measured = if runs(project) { measured.next() } else { None };
        let mut measured = measured.filter(|measured| measured["state"] != "unknown").unwrap_or_else(unknown);
        // Without systemd, the database says how it is.
        if measured["source"] == "none" {
            measured["state"] = project["dbState"].clone();
        }
        if let (Some(project), Value::Object(measured)) = (project.as_object_mut(), measured) {
            project.shift_remove("has_runtime");
            project.extend(measured);
        }
    }
    data(projects)
}
