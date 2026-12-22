//! What is kept of the conversation about a project, messages that wait for it, and
//! what could be said next.

use std::{
    collections::HashMap,
    env::var,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

use axum::extract::{Path, Query, State};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::OnceCell;
use uuid::Uuid;

use super::{edit_project, open_project, whole_number};
use crate::{
    Shared,
    engine::suggester,
    http::{Answer, Failure, Json, User, answer, data, fail},
    limits::{MAX_HISTORY, MAX_LISTED_ACCOUNTS, MAX_QUEUE, MODELS_AGE, SUGGESTION_TIMEOUT},
    params,
    rate::{Budget, Limiter, is_off},
    thinking::Thinking,
    zod::{Schema, is_uuid, object, text},
};

/// The models of an account, or why it has none. Several can wait for them.
type Listed = Arc<OnceCell<Vec<Value>>>;

pub struct Chats {
    suggestions: Option<Limiter>,
    models: Mutex<HashMap<String, (Instant, Listed)>>,
}

impl Chats {
    pub fn from_env() -> Self {
        let most = var("SUGGEST_RATE_LIMIT_PER_MIN").ok().and_then(|most| most.trim().parse().ok()).unwrap_or(10);
        Self::new(if is_off() { 0 } else { most })
    }

    /// With how many suggestions someone can have in a minute; 0 is any number.
    pub fn new(suggestions: u32) -> Self {
        let suggestions = (suggestions > 0).then(|| Limiter::new(suggestions, Duration::from_secs(60)));
        Self { suggestions, models: Mutex::default() }
    }

    fn listed(&self, account: &str) -> Listed {
        let mut models = self.models.lock();
        models.retain(|_, (since, _)| since.elapsed() < MODELS_AGE);
        if models.len() >= MAX_LISTED_ACCOUNTS {
            models.clear();
        }
        models.entry(account.to_owned()).or_insert_with(|| (Instant::now(), Listed::default())).1.clone()
    }
}

pub async fn history(
    State(app): State<Shared>,
    User(user): User,
    Path(project): Path<String>,
    Query(asked): Query<HashMap<String, String>>,
) -> Answer {
    open_project(&app, &project, user).await?;
    let limit = if asked.get("all").is_some_and(|all| all == "true") {
        MAX_HISTORY
    } else {
        // 0 is no limit given, as it was.
        let limit = asked.get("limit").and_then(|limit| whole_number(limit)).filter(|limit| *limit != 0);
        limit.unwrap_or(50).clamp(1, 200)
    };
    const QUERY: &str = "
        SELECT id, role, coalesce(content, pgp_sym_decrypt(encrypted_content::bytea, $4)) AS content, tool_calls,
          suggestions, tool_actions, attachments, sent_by_user_id, display_name, user_color, created_at, version_sha,
          had_tool_calls, thinking_content
        FROM ai_messages
        WHERE session_id = (SELECT id FROM ai_sessions WHERE project_id = $1 ORDER BY created_at DESC LIMIT 1)
          AND ($2::text IS NULL OR (created_at, id) < (
            SELECT before.created_at, before.id FROM ai_messages before
            WHERE before.id::text = lower($2) AND before.session_id = ai_messages.session_id))
        ORDER BY created_at DESC, id DESC LIMIT $3";
    // One more shows whether there are others.
    let values = params![&project, asked.get("before").map(String::as_str), limit + 1, &app.ai.passphrase];
    let mut messages = app.db.all(QUERY, values).await?;
    let more = messages.len() as i64 > limit;
    messages.truncate(limit as usize);
    messages.reverse();
    answer(200, json!({ "data": messages, "hasMore": more }))
}

/// Whether the AI is answering now, and which stream to follow.
pub async fn status(State(app): State<Shared>, User(user): User, Path(project): Path<String>) -> Answer {
    open_project(&app, &project, user).await?;
    const QUERY: &str = "
        SELECT true AS streaming, message_id AS \"messageId\", started_at AS \"startedAt\" FROM ai_active_streams
        WHERE project_id = $1 AND started_at > now() - interval '5 minutes'";
    let found = app.db.one(QUERY, params![&project]).await?;
    answer(200, found.unwrap_or_else(|| json!({ "streaming": false })))
}

pub async fn clear(State(app): State<Shared>, User(user): User, Path(project): Path<String>) -> Answer {
    edit_project(&app, &project, user).await?;
    // The AI would remember it, and take it up again after a restart.
    const QUERY: &str = "
        WITH session AS (SELECT id FROM ai_sessions WHERE project_id = $1 ORDER BY created_at DESC LIMIT 1),
          gone AS (DELETE FROM ai_messages WHERE session_id = (SELECT id FROM session)),
          forgotten AS (UPDATE ai_sessions SET copilot_session_id = NULL WHERE project_id = $1)
        SELECT pg_notify('project_context', $1)::text";
    app.db.all(QUERY, params![&project]).await?;
    data(json!({ "cleared": true }))
}

static WAITING: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("content", text().min(1).max(32_000)),
        ("displayName", text().optional()),
        ("userColor", text().optional()),
    ])
});

pub async fn queue(State(app): State<Shared>, User(user): User, Path(project): Path<String>) -> Answer {
    open_project(&app, &project, user).await?;
    data(waiting(&app, &project).await?)
}

async fn waiting(app: &Shared, project: &str) -> Result<Vec<Value>, Failure> {
    const QUERY: &str = "
        SELECT id, user_id, display_name, user_color, content, position, status, created_at FROM ai_message_queue
        WHERE project_id = $1 AND status = 'queued' ORDER BY position, created_at";
    Ok(app.db.all(QUERY, params![project]).await?)
}

/// Shows everyone in the project what waits.
async fn show(app: &Shared, project: &str) -> Result<(), Failure> {
    let queue: Vec<_> = waiting(app, project).await?.iter().map(|message| {
        let start: String = message["content"].as_str().unwrap_or_default().chars().take(100).collect();
        json!({
            "id": message["id"], "userId": message["user_id"], "displayName": message["display_name"],
            "content": start, "position": message["position"],
        })
    }).collect();
    app.live.tell(project, json!({ "type": "ai:queue-update", "queue": queue }));
    Ok(())
}

pub async fn wait(State(app): State<Shared>, User(user): User, Path(project): Path<String>, body: Json) -> Answer {
    edit_project(&app, &project, user).await?;
    let body = body.validated(&WAITING)?;
    const QUERY: &str = "
        INSERT INTO ai_message_queue (project_id, user_id, display_name, user_color, content, position)
        SELECT $1, $2, $3, $4, $5, coalesce(max(position), 0) + 1 FROM ai_message_queue
        WHERE project_id = $1 AND status = 'queued' HAVING count(*) < $6
        RETURNING id, position";
    let text = |name: &str| body[name].as_str().unwrap_or_default();
    let values = params![&project, user, text("displayName"), text("userColor"), text("content"), MAX_QUEUE];
    let Some(added) = app.db.one(QUERY, values).await? else { return fail(429, "Too many messages are waiting") };
    show(&app, &project).await?;
    data(added)
}

pub async fn cancel(
    State(app): State<Shared>,
    User(user): User,
    Path((project, message)): Path<(String, String)>,
) -> Answer {
    edit_project(&app, &project, user).await?;
    const QUERY: &str = "
        UPDATE ai_message_queue SET status = 'cancelled', completed_at = now()
        WHERE id = $1 AND project_id = $2 AND status = 'queued'";
    app.db.all(QUERY, params![message.parse::<Uuid>().ok(), &project]).await?;
    show(&app, &project).await?;
    data(json!({ "cancelled": true }))
}

pub async fn modes() -> Answer {
    let mode = |id: &str, label: &str, description: &str| json!({ "id": id, "label": label, "description": description });
    let mut agent = mode("agent", "Agent", "AI builds, edits, and runs your project using tools.");
    agent["default"] = true.into();
    data(json!([
        agent,
        mode("plan", "Plan", "AI returns a structured build plan; no files written."),
        mode("visual-edit", "Visual Edit", "Targeted edit on a selected element in Design View."),
        mode("chat", "Chat", "Plain Q&A — no tool calls, no file writes."),
    ]))
}

static SAID: LazyLock<Schema> = LazyLock::new(|| {
    object([("lastAssistantMessage", text().min(1).max(4000)), ("userPrompt", text().min(1).max(4000))])
});

const RULES: &str = "You generate short, contextual next-step suggestion chips for an AI app builder. Given the user's \
last prompt and the AI's response, return exactly 4 suggestions as a JSON array of strings. Each suggestion should be 2-6 \
words, actionable, and relevant to what was just built. Do NOT include generic suggestions. Focus on what the user would \
logically want to do next with THIS specific app. Return ONLY the JSON array, no other text. Do NOT wrap in markdown code \
fences.";

/// The first list of texts in an answer, after what the model thought.
fn read(answer: &str) -> Vec<String> {
    let mut thinking = Thinking::default();
    let mut said = thinking.push(answer);
    said.push_str(&thinking.finish());
    let lists = said.match_indices('[').map(|(at, _)| serde_json::Deserializer::from_str(&said[at..]).into_iter::<Vec<Value>>().next());
    let list = lists.flatten().flatten().next().unwrap_or_default();
    let texts = list.iter().filter_map(Value::as_str).map(|text| text.trim().chars().take(100).collect::<String>());
    texts.filter(|text| !text.is_empty()).take(5).collect()
}

/// What could be asked for next. Nothing when no AI can say it.
pub async fn suggest(State(app): State<Shared>, User(user): User, Path(project): Path<String>, body: Json) -> Answer {
    edit_project(&app, &project, user).await?;
    let body = body.validated(&SAID)?;
    const QUERY: &str = "
        SELECT p.workspace_id, u.is_platform_admin FROM projects p JOIN users u ON u.id = $2 WHERE p.id = $1";
    let found = app.db.one(QUERY, params![&project, user]).await?.unwrap_or_default();
    if let Some(limiter) = &app.chats.suggestions
        && found["is_platform_admin"] != true
        && let Budget::Spent(_) = limiter.take(user.to_string(), Instant::now())
    {
        return fail(429, "Too many requests, please try again later");
    }
    let Some(workspace) = found["workspace_id"].as_str().and_then(|id| id.parse().ok()) else { return data(json!([])) };
    let engine = suggester(&app, workspace).await?;
    if engine.is_none() {
        return data(json!([]));
    }
    let start = |name: &str, most| body[name].as_str().unwrap_or_default().chars().take(most).collect::<String>();
    let question = format!(
        "User asked: \"{}\"\n\nAI built: \"{}\"\n\nReturn 4 contextual next-step suggestions as a JSON array:",
        start("userPrompt", 200), start("lastAssistantMessage", 500),
    );
    let suggestions = match engine.ask(&app, RULES, &question, SUGGESTION_TIMEOUT).await {
        Ok(answer) => read(&answer),
        Err(error) => {
            tracing::warn!("no suggestions for {project}: {error}");
            Vec::new()
        }
    };
    if !suggestions.is_empty() {
        const SAVE: &str = "
            UPDATE ai_messages SET suggestions = $2 WHERE id = (
              SELECT id FROM ai_messages WHERE role = 'assistant' AND session_id = (
                SELECT id FROM ai_sessions WHERE project_id = $1 ORDER BY created_at DESC LIMIT 1)
              ORDER BY created_at DESC LIMIT 1)";
        app.db.all(SAVE, params![&project, crate::db::json(&json!(suggestions))]).await?;
    }
    data(suggestions)
}

/// The models of an account of GitHub Copilot that the user may use, or of the
/// one that the server is signed in with.
pub async fn models(
    State(app): State<Shared>,
    User(user): User,
    Query(asked): Query<HashMap<String, String>>,
) -> Answer {
    let account = asked.get("copilotAccountId").filter(|id| !id.is_empty());
    let mut token = None;
    if let Some(id) = account {
        const QUERY: &str = "
            SELECT pgp_sym_decrypt(a.encrypted_token::bytea, $2) AS token FROM github_copilot_accounts a
            WHERE a.id = $1 AND a.is_valid AND (
              EXISTS (SELECT FROM users WHERE id = $3 AND is_platform_admin)
              OR (a.scope = 'workspace' OR a.owner_user_id = $3)
                AND EXISTS (SELECT FROM workspace_members WHERE workspace_id = a.workspace_id AND user_id = $3))";
        let row = if is_uuid(id) { app.db.one(QUERY, params![id, &app.ai.passphrase, user]).await? } else { None };
        token = row.and_then(|row| row["token"].as_str().map(str::to_owned));
        if token.is_none() {
            return answer(200, json!({ "data": [], "error": "Account not found" }));
        }
    }
    let listed = app.chats.listed(account.map_or("", String::as_str));
    let list = async || {
        let models = match &token {
            Some(token) => app.ai.engines.check_token(token).await?,
            None => app.ai.engines.get("ask", None).await?.models().await?,
        };
        Ok::<_, rigo_agent::Error>(models.iter().map(|model| json!(model)).collect())
    };
    match listed.get_or_try_init(list).await {
        Ok(models) => data(models.as_slice()),
        Err(error) => answer(200, json!({ "data": [], "error": error.to_string() })),
    }
}

/// Whether the server is signed in to GitHub Copilot.
pub async fn signed_in(State(app): State<Shared>, User(_): User) -> Answer {
    let status = async { app.ai.engines.get("ask", None).await?.auth_status().await };
    match status.await {
        Ok(status) => data(json!(status)),
        Err(error) => answer(200, json!({ "data": { "authenticated": false }, "error": error.to_string() })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggestions_are_found_in_an_answer() {
        assert_eq!(read(r#"["Add a cart", " Dark mode ", 3, ""]"#), ["Add a cart", "Dark mode"]);
        assert_eq!(read("<think>[\"no\"]</think>Here [you] go:\n```json\n[\"a [b]\"]\n```"), ["a [b]"]);
        assert_eq!(read(r#"["1","2","3","4","5","6"]"#).len(), 5);
        assert!(read("Sorry, [no").is_empty());
    }

    #[test]
    fn lists_of_models_are_not_kept_for_everyone() {
        let chats = Chats::new(0);
        for account in 0..MAX_LISTED_ACCOUNTS * 2 {
            chats.listed(&account.to_string());
        }
        assert!(chats.models.lock().len() <= MAX_LISTED_ACCOUNTS);
        assert!(Arc::ptr_eq(&chats.listed("a"), &chats.listed("a")));
    }
}
