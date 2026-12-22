//! How much the AI shows of its thinking, and what it is always told: for a
//! workspace and for one of its members.

use std::sync::LazyLock;

use axum::extract::{Path, State};
use serde_json::{Value, json};

use super::{check_admin, check_member};
use crate::{
    Shared,
    http::{Answer, Failure, Json, User, data, refuse},
    params,
    zod::{Schema, object, one_of, text},
};

const SHOWN: &[&str] = &["auto", "always-show", "hide"];

static WORKSPACE: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("defaultThinkingVisibility", one_of(SHOWN).optional()),
        ("defaultSystemPrompt", text().max(4096).nullish()),
    ])
});
static PERSONAL: LazyLock<Schema> = LazyLock::new(|| {
    object([("thinkingVisibility", one_of(SHOWN).optional()), ("systemPromptOverride", text().max(4096).nullish())])
});

fn parse(body: Json, schema: &Schema) -> Result<Value, Failure> {
    let body = body.value().unwrap_or_else(|_| json!({}));
    schema.parse(&body).or_else(|issues| refuse(400, json!({ "error": "Invalid payload", "issues": issues })))
}

pub async fn read(State(app): State<Shared>, User(user): User, Path(workspace): Path<String>) -> Answer {
    check_member(&app, &workspace, user).await?;
    const QUERY: &str = "
        SELECT default_thinking_visibility AS \"defaultThinkingVisibility\",
          default_system_prompt AS \"defaultSystemPrompt\",
          default_embedding_provider_id AS \"defaultEmbeddingProviderId\",
          default_embedding_model AS \"defaultEmbeddingModel\"
        FROM workspace_ai_settings WHERE workspace_id = $1";
    let none = || {
        json!({
            "defaultThinkingVisibility": "hide",
            "defaultSystemPrompt": null,
            "defaultEmbeddingProviderId": null,
            "defaultEmbeddingModel": null,
        })
    };
    data(app.db.one(QUERY, params![&workspace]).await?.unwrap_or_else(none))
}

pub async fn update(State(app): State<Shared>, User(user): User, Path(workspace): Path<String>, body: Json) -> Answer {
    check_admin(&app, &workspace, user).await?;
    let body = parse(body, &WORKSPACE)?;
    const QUERY: &str = "
        INSERT INTO workspace_ai_settings
          (workspace_id, updated_by, default_thinking_visibility, default_system_prompt)
        VALUES ($1, $2, coalesce($3, 'hide'), $4)
        ON CONFLICT (workspace_id) DO UPDATE SET
          default_thinking_visibility = coalesce($3, workspace_ai_settings.default_thinking_visibility),
          default_system_prompt = $4,
          updated_by = $2,
          updated_at = now()
        RETURNING default_thinking_visibility AS \"defaultThinkingVisibility\",
          default_system_prompt AS \"defaultSystemPrompt\"";
    let [shown, prompt] = ["defaultThinkingVisibility", "defaultSystemPrompt"].map(|name| body[name].as_str());
    data(app.db.one(QUERY, params![&workspace, user, shown, prompt]).await?.unwrap_or_default())
}

pub async fn read_mine(State(app): State<Shared>, User(user): User, Path(workspace): Path<String>) -> Answer {
    check_member(&app, &workspace, user).await?;
    const QUERY: &str = "
        SELECT thinking_visibility AS \"thinkingVisibility\", system_prompt_override AS \"systemPromptOverride\"
        FROM user_ai_preferences WHERE workspace_id = $1 AND user_id = $2";
    let none = || json!({ "thinkingVisibility": "hide", "systemPromptOverride": null });
    data(app.db.one(QUERY, params![&workspace, user]).await?.unwrap_or_else(none))
}

pub async fn update_mine(
    State(app): State<Shared>,
    User(user): User,
    Path(workspace): Path<String>,
    body: Json,
) -> Answer {
    check_member(&app, &workspace, user).await?;
    let body = parse(body, &PERSONAL)?;
    const QUERY: &str = "
        INSERT INTO user_ai_preferences
          (workspace_id, user_id, source, thinking_visibility, system_prompt_override)
        VALUES ($1, $2, 'copilot', coalesce($3, 'hide'), $4)
        ON CONFLICT (workspace_id, user_id) DO UPDATE SET
          thinking_visibility = coalesce($3, user_ai_preferences.thinking_visibility),
          system_prompt_override = $4,
          updated_at = now()
        RETURNING thinking_visibility AS \"thinkingVisibility\", system_prompt_override AS \"systemPromptOverride\"";
    let [shown, prompt] = ["thinkingVisibility", "systemPromptOverride"].map(|name| body[name].as_str());
    data(app.db.one(QUERY, params![&workspace, user, shown, prompt]).await?.unwrap_or_default())
}
