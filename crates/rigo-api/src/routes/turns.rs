//! Messages to the AI: whoever writes one starts a turn, and anyone in the project
//! can follow it.

use std::{collections::HashMap, convert::Infallible, sync::LazyLock, time::{Duration, Instant}};

use axum::{
    extract::{Path, Query, State},
    response::{IntoResponse, Response, Sse, sse::Event},
};
use futures_util::{Stream, stream::unfold};
use serde_json::{Value, json};
use tokio::time::timeout;
use uuid::Uuid;

use super::{check_project, edit_project, open_project, projects::{self, Found}};
use crate::{
    Shared, credits,
    http::{Answer, Failure, Json, User, answer, data, fail, refuse},
    limits::MAX_CHAT_BODY,
    params,
    rate::Budget,
    turn::{self, Refused, Running, Task, shown::{Follower, numbered}},
    zod::{Schema, list, object, one_of, text, trim, uuid},
};

/// Bodies of messages.
type Large = Json<MAX_CHAT_BODY>;

const QUIET: Duration = Duration::from_secs(10);

static SEND: LazyLock<Schema> = LazyLock::new(|| {
    let attachment = object([("type", text()), ("data", text()), ("name", text())]);
    object([
        ("content", text().max(100_000)),
        ("displayContent", text().max(4000).optional()),
        ("mode", one_of(&["agent", "plan", "visual-edit", "chat"]).default("agent")),
        ("model", text().optional()),
        ("providerId", uuid().optional()),
        ("copilotAccountId", uuid().optional()),
        ("attachments", list(attachment).max(5).optional()),
        ("projectFiles", list(text().max(500)).max(10).optional()),
    ])
});

static FIX: LazyLock<Schema> =
    LazyLock::new(|| object([("error", text().min(1).max(16_000)), ("context", text().max(4000).optional())]));

/// Where a stream for a browser is.
enum Step {
    /// With whether the events have numbers.
    Follow(Follower, bool),
    /// The last thing to say.
    Last(&'static str),
    End,
}

fn stream(first: Step) -> Response {
    let events = unfold(first, |step| async {
        let event = |text: String| Ok::<_, Infallible>(Event::default().data(text));
        match step {
            Step::Follow(mut follower, numbers) => Some(match timeout(QUIET, follower.next()).await {
                Ok(Some((number, shown))) => {
                    let shown = if numbers { numbered(number, &shown) } else { shown.to_string() };
                    (event(shown), Step::Follow(follower, numbers))
                }
                Ok(None) => {
                    let last = if numbers { r#"{"type":"complete"}"# } else { "[DONE]" };
                    (event(last.into()), Step::End)
                }
                Err(_) => (event(r#"{"type":"keep_alive"}"#.into()), Step::Follow(follower, numbers)),
            }),
            Step::Last(last) => Some((event(last.into()), Step::End)),
            Step::End => None,
        }
    });
    sse(events)
}

fn sse(events: impl Stream<Item = Result<Event, Infallible>> + Send + 'static) -> Response {
    ([("x-accel-buffering", "no")], Sse::new(events)).into_response()
}

/// Checks whether somebody may write to the AI of a project now.
async fn enter(app: &Shared, project: &str, user: Uuid) -> Result<Found, Failure> {
    let found = projects::find(app, project, user).await?;
    if !found.can_edit() {
        return fail(403, "Viewers cannot use AI chat");
    }
    const QUERY: &str = "
        SELECT u.is_platform_admin AS admin, s.enabled FROM users u
        LEFT JOIN project_ai_settings s ON s.project_id = $1 WHERE u.id = $2";
    let row = app.db.one(QUERY, params![check_project(project)?, user]).await?.unwrap_or_default();
    if let Some(limiter) = &app.chats.turns
        && row["admin"] != true
        && let Budget::Spent(_) = limiter.take(user.to_string(), Instant::now())
    {
        return fail(429, "Too many requests, please try again later");
    }
    if row["enabled"] == false {
        return refuse(503, json!({
            "error": "Doable AI is disabled for this project", "code": "AI_DISABLED_FOR_PROJECT",
            "hint": "Re-enable in Project Settings → Doable AI to resume chat.",
        }));
    }
    let credits = credits::balance(&app.db, &user.to_string(), found.workspace()).await?;
    let unlimited = credits["plan_type"] == "enterprise";
    if !unlimited && credits["total_available"].as_f64().is_none_or(|left| left < 1.0) {
        return refuse(429, json!({ "error": "Insufficient credits", "credits": credits }));
    }
    Ok(found)
}

async fn start(app: &Shared, task: Task) -> Answer {
    match turn::start(app, task).await {
        Ok(running) => Ok(stream(Step::Follow(running.shown.follow(0), false))),
        Err(Refused::Working) => {
            fail(409, "The AI is still working on the last message in this project. Wait until it is done, or stop it first.")
        }
        Err(Refused::Full) => fail(503, "Server busy — too many concurrent AI sessions. Please try again in a few minutes."),
    }
}

pub async fn send(State(app): State<Shared>, User(user): User, Path(project): Path<String>, body: Large) -> Answer {
    let mut body = body.validated(&SEND)?;
    let content = trim(body["content"].as_str().unwrap_or_default()).to_owned();
    if content.is_empty() {
        return crate::http::wrong(&[json!({
            "code": "custom", "path": ["content"], "message": "content must be non-empty after trim",
        })]);
    }
    let found = enter(&app, &project, user).await?;
    let id = check_project(&project)?;
    if found.member.is_none() && found.project["visibility"] == "public" {
        const VISIT: &str = "
            WITH visit AS (
              INSERT INTO share_link_visits (project_id, visitor_user_id) VALUES ($1, $2)
              ON CONFLICT (project_id, visitor_user_id) DO UPDATE SET
                visit_count = share_link_visits.visit_count + 1, last_visited_at = now())
            UPDATE public_projects SET view_count = view_count + 1 WHERE project_id = $1";
        app.db.all(VISIT, params![id, user]).await?;
    }
    let mut all = |name: &str| match body[name].take() {
        Value::Array(all) => all,
        _ => Vec::new(),
    };
    let (attachments, files) = (all("attachments"), all("projectFiles"));
    let text = |name: &str| body[name].as_str().filter(|text| !text.is_empty()).map(str::to_owned);
    let task = Task {
        project: id,
        workspace: found.workspace().into(),
        user,
        content,
        display: text("displayContent"),
        mode: text("mode").unwrap_or_default(),
        model: text("model"),
        provider: text("providerId"),
        account: text("copilotAccountId"),
        attachments,
        files: files.iter().filter_map(|name| name.as_str().map(str::to_owned)).collect(),
        error: None,
    };
    start(&app, task).await
}

/// Has the AI repair what a browser found in the preview.
pub async fn fix(State(app): State<Shared>, User(user): User, Path(project): Path<String>, body: Json) -> Answer {
    let body = body.validated(&FIX)?;
    let found = enter(&app, &project, user).await?;
    let id = check_project(&project)?;
    if !tokio::fs::try_exists(app.projects.join(id.to_string()).join("package.json")).await? {
        return fail(400, "Project is not scaffolded.");
    }
    const QUERY: &str = "SELECT id FROM ai_sessions WHERE project_id = $1 LIMIT 1";
    if app.db.one(QUERY, params![id.to_string()]).await?.is_none() {
        return fail(400, "No active chat session for this project. Send a chat message first.");
    }
    let text = |name: &str| body[name].as_str().unwrap_or_default().to_owned();
    let task = Task {
        project: id,
        workspace: found.workspace().into(),
        user,
        mode: "agent".into(),
        error: Some((text("error"), text("context"))),
        ..Task::default()
    };
    start(&app, task).await
}

pub async fn abort(State(app): State<Shared>, User(user): User, Path(project): Path<String>) -> Answer {
    edit_project(&app, &project, user).await?;
    if let Some(running) = app.turns.now(check_project(&project)?) {
        running.stop();
    }
    data(json!({ "aborted": true }))
}

/// The answer to a question that a tool has asked.
pub async fn reply(State(app): State<Shared>, User(user): User, Path(project): Path<String>, body: Json) -> Answer {
    edit_project(&app, &project, user).await?;
    let no = |status, why: &str| answer(status, json!({ "ok": false, "error": why }));
    let Ok(body) = body.value() else { return no(400, "invalid JSON body") };
    let Some(request) = body["requestId"].as_str().filter(|id| !id.is_empty()) else {
        return no(400, "requestId required");
    };
    let asked = json!({
        "project": check_project(&project)?.to_string(), "request": request,
        "value": body["value"].as_str().unwrap_or_default(), "freeform": body["freeform"] == true,
    });
    let found = app.gateway.ask("/internal/turn/answer", &app.internal_secret, &asked).await?;
    if found["found"] == true { answer(200, json!({ "ok": true })) } else { no(409, "no matching pending request") }
}

pub async fn status(State(app): State<Shared>, User(user): User, Path(project): Path<String>) -> Answer {
    open_project(&app, &project, user).await?;
    let Some(running) = app.turns.now(check_project(&project)?) else { return answer(200, json!({ "active": false })) };
    answer(200, json!({
        "active": true, "mode": running.mode, "startedAt": running.trace.began().timestamp_millis(),
        "elapsed": running.trace.elapsed(),
    }))
}

/// What is written down about the turn that runs, or about the last one.
pub async fn trace(State(app): State<Shared>, User(user): User, Path(project): Path<String>) -> Answer {
    open_project(&app, &project, user).await?;
    let id = check_project(&project)?;
    if let Some(running) = app.turns.now(id) {
        return answer(200, running.trace.shown());
    }
    const QUERY: &str = "
        SELECT id, events, status, duration_ms, tool_call_count, auto_continue_count, thinking_chars, response_chars,
          turn_started_at, turn_ended_at, error_message
        FROM chat_traces WHERE project_id = $1 ORDER BY created_at DESC LIMIT 1";
    answer(200, json!({ "active": false, "trace": app.db.one(QUERY, params![id]).await? }))
}

/// Follows a turn from where a browser has lost it.
pub async fn resume(
    State(app): State<Shared>,
    User(user): User,
    Path(project): Path<String>,
    Query(asked): Query<HashMap<String, String>>,
) -> Answer {
    open_project(&app, &project, user).await?;
    let Some(message) = asked.get("messageId").filter(|id| !id.is_empty()) else {
        return fail(400, "messageId query param required");
    };
    let after = asked.get("lastSeq").and_then(|number| number.parse().ok()).unwrap_or(0);
    let is_it = |running: &std::sync::Arc<Running>| running.id.to_string() == *message;
    Ok(stream(match app.turns.last(check_project(&project)?).filter(is_it) {
        Some(running) => Step::Follow(running.shown.follow(after), true),
        // The history has it.
        None => Step::Last(r#"{"type":"already_complete"}"#),
    }))
}
