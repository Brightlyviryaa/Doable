//! The plan that the AI made for a project, step by step.

use std::sync::LazyLock;

use axum::extract::{Path, State};
use serde_json::{Map, Value, json};
use tokio::{task::spawn_blocking, time::timeout};
use uuid::Uuid;

use super::{community::execute, projects::find};
use crate::{
    Shared,
    db::json as as_json,
    files,
    http::{Answer, Failure, Json, User, answer, data, fail},
    limits::QUERY_TIMEOUT,
    params,
    zod::{Schema, list, object, text},
};

const MISSING: &str = "Plan not found";

static NAMED: LazyLock<Schema> = LazyLock::new(|| object([("planId", text().min(1))]));

static UPDATE: LazyLock<Schema> = LazyLock::new(|| {
    let step = object([
        ("id", text().optional()),
        ("order", Schema::Number { whole: true, min: Some(1.0), max: Some(i32::MAX.into()) }),
        ("title", text().min(1)),
        ("description", text().min(1)),
        ("details", text().optional()),
        ("filePaths", list(text()).optional()),
    ]);
    object([("planId", text().min(1)), ("steps", list(step).min(1))])
});

/// The id of a project that the user may change.
async fn editable(app: &Shared, id: &str, user: Uuid) -> Result<String, Failure> {
    let found = find(app, id, user).await?;
    if !found.can_edit() {
        return fail(403, "You can only view this project");
    }
    Ok(found.project["id"].as_str().unwrap_or_default().to_owned())
}

/// Without a name, the plan that is worked on.
async fn load(app: &Shared, project: &str, plan: Option<&str>) -> Result<Option<Value>, Failure> {
    const PLAN: &str = "
        SELECT id, project_id AS \"projectId\", summary, complexity, status, original_prompt AS \"originalPrompt\",
          clarification_answers AS \"clarificationAnswers\", created_at AS \"createdAt\",
          approved_at AS \"approvedAt\", completed_at AS \"completedAt\"
        FROM plans WHERE project_id = $1 AND CASE WHEN $2::text IS NULL
          THEN status IN ('draft', 'approved', 'in_progress') ELSE id = $2 END
        ORDER BY created_at DESC LIMIT 1";
    const STEPS: &str = "
        SELECT id, \"order\", title, description, details, status, file_paths AS \"filePaths\"
        FROM plan_steps WHERE plan_id = $1 ORDER BY \"order\"";
    let given = |row: Value| match row {
        Value::Object(row) => row.into_iter().filter(|(_, value)| !value.is_null()).collect(),
        _ => Map::new(),
    };
    let Some(plan) = app.db.one(PLAN, params![project, plan]).await? else { return Ok(None) };
    let mut plan = given(plan);
    let steps = app.db.all(STEPS, params![plan["id"].as_str()]).await?;
    plan.insert("steps".into(), steps.into_iter().map(|step| Value::from(given(step))).collect());
    Ok(Some(plan.into()))
}

/// How the AI reads it.
fn markdown(plan: &Value) -> String {
    let part = |of: &Value, name: &str| of[name].as_str().unwrap_or_default().to_owned();
    let mut text = format!("# Plan\n\n{}\n\n**Complexity:** {}\n\n", part(plan, "summary"), part(plan, "complexity"));
    for step in plan["steps"].as_array().into_iter().flatten() {
        text += &format!("## {}. {}\n\n{}\n\n", step["order"], part(step, "title"), part(step, "description"));
        let details = part(step, "details");
        if !details.is_empty() {
            text += &format!("**Details:** {details}\n\n");
        }
        let files: Vec<_> = step["filePaths"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        if !files.is_empty() {
            text += &format!("**Files:** {}\n\n", files.join(", "));
        }
    }
    text
}

/// Keeps the file for the AI the same as the plan. The one in the database counts.
async fn write(app: &Shared, project: &str, text: String) -> Result<(), Failure> {
    let root = app.projects.join(project);
    let written = spawn_blocking(move || {
        std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
        files::write(&root, ".doable/plan.md", &text)
    });
    if let Err(error) = written.await? {
        tracing::warn!("cannot write the plan of project {project}: {error}");
    }
    Ok(())
}

pub async fn read(State(app): State<Shared>, User(user): User, Path(id): Path<String>) -> Answer {
    let found = find(&app, &id, user).await?;
    data(load(&app, found.project["id"].as_str().unwrap_or_default(), None).await?)
}

pub async fn approve(State(app): State<Shared>, User(user): User, Path(id): Path<String>, body: Json) -> Answer {
    let project = editable(&app, &id, user).await?;
    let body = body.validated(&NAMED)?;
    const QUERY: &str =
        "UPDATE plans SET status = 'approved', approved_at = now() WHERE id = $1 AND project_id = $2 RETURNING id";
    match app.db.one(QUERY, params![body["planId"].as_str(), &project]).await? {
        Some(_) => answer(200, json!({ "success": true })),
        None => fail(404, MISSING),
    }
}

pub async fn update(State(app): State<Shared>, User(user): User, Path(id): Path<String>, body: Json) -> Answer {
    let project = editable(&app, &id, user).await?;
    let body = body.validated(&UPDATE)?;
    let plan = body["planId"].as_str().unwrap_or_default();
    let work = async {
        let mut client = app.db.pool().get().await?;
        let work = client.transaction().await?;
        const LOCK: &str = "SELECT id FROM plans WHERE id = $1 AND project_id = $2 FOR UPDATE";
        if execute(&work, LOCK, params![plan, &project]).await? == 0 {
            return fail(404, MISSING);
        }
        execute(&work, "DELETE FROM plan_steps WHERE plan_id = $1", params![plan]).await?;
        const ADD: &str = "
            INSERT INTO plan_steps (id, plan_id, \"order\", title, description, details, status, file_paths)
            SELECT coalesce(id, gen_random_uuid()::text), $1, \"order\", title, description, details, 'pending',
              \"filePaths\"
            FROM jsonb_to_recordset($2::jsonb)
              AS step (id text, \"order\" int, title text, description text, details text, \"filePaths\" text[])
            ON CONFLICT DO NOTHING";
        let count = body["steps"].as_array().map_or(0, Vec::len) as u64;
        if execute(&work, ADD, params![plan, as_json(&body["steps"])]).await? != count {
            return fail(400, "The id of a step is already used");
        }
        Ok::<_, Failure>(work.commit().await?)
    };
    timeout(QUERY_TIMEOUT, work).await??;
    let Some(plan) = load(&app, &project, Some(plan)).await? else { return fail(404, MISSING) };
    write(&app, &project, markdown(&plan)).await?;
    answer(200, json!({ "success": true, "data": plan }))
}

pub async fn abandon(State(app): State<Shared>, User(user): User, Path(id): Path<String>, body: Json) -> Answer {
    let project = editable(&app, &id, user).await?;
    let body = body.validated(&NAMED)?;
    const QUERY: &str = "UPDATE plans SET status = 'abandoned' WHERE id = $1 AND project_id = $2 RETURNING id";
    if app.db.one(QUERY, params![body["planId"].as_str(), &project]).await?.is_none() {
        return fail(404, MISSING);
    }
    write(&app, &project, String::new()).await?;
    answer(200, json!({ "success": true }))
}
