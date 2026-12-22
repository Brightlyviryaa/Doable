//! What the AI inside a project's app may use, and what it used.

use std::{collections::HashMap, env::var, sync::LazyLock};

use axum::{
    extract::{Path, Query, State},
    http::header,
    response::IntoResponse,
};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::projects::{Found, find};
use crate::{
    Shared, db,
    http::{Answer, Failure, Json, User, data, fail, refuse},
    params,
    zod::{Bool, Positive, Schema, list, object, one_of, text, uuid},
};

type One = Path<String>;
type Asked = Query<HashMap<String, String>>;

static UPDATE: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("enabled", Bool.optional()),
        ("defaultModel", text().nullish()),
        ("modelAllowlist", list(text()).nullish()),
        ("budgetTokens", Positive.nullish()),
        ("budgetWindowSec", Positive.nullish()),
        ("perUserBudgetTokens", Positive.nullish()),
        ("maxInputTokens", Positive.nullish()),
        ("maxOutputTokens", Positive.nullish()),
        ("maxTurnsPerSession", Positive.nullish()),
        ("systemPrompt", text().max(8_000).nullish()),
        ("embeddingModel", text().nullish()),
        ("embeddingProviderId", uuid().nullish()),
        ("thinkingVisibility", one_of(&["auto", "always-show", "hide"]).optional()),
        ("systemPromptOverride", text().max(4_096).nullish()),
        ("chatModelOverride", text().max(120).nullish()),
        ("embeddingModelOverride", text().max(120).nullish()),
    ])
});

async fn open(app: &Shared, id: &str, user: Uuid) -> Result<Found, Failure> {
    if var("DOABLE_APP_AI_ENABLED").is_ok_and(|value| value == "0") {
        return fail(404, "Not found");
    }
    find(app, id, user).await
}

async fn settings(app: &Shared, id: &str) -> Answer {
    const QUERY: &str = "
        SELECT coalesce(s.enabled, true) AS enabled, default_model AS \"defaultModel\",
          model_allowlist AS \"modelAllowlist\", budget_tokens::float8 AS \"budgetTokens\",
          budget_window_sec AS \"budgetWindowSec\", per_user_budget_tokens::float8 AS \"perUserBudgetTokens\",
          max_input_tokens AS \"maxInputTokens\", max_output_tokens AS \"maxOutputTokens\",
          max_turns_per_session AS \"maxTurnsPerSession\", system_prompt AS \"systemPrompt\",
          embedding_model AS \"embeddingModel\", embedding_provider_id AS \"embeddingProviderId\",
          coalesce(thinking_visibility, 'hide') AS \"thinkingVisibility\",
          system_prompt_override AS \"systemPromptOverride\", chat_model_override AS \"chatModelOverride\",
          embedding_model_override AS \"embeddingModelOverride\"
        FROM projects p LEFT JOIN project_ai_settings s ON s.project_id = p.id WHERE p.id = $1";
    data(app.db.one(QUERY, params![id]).await?.unwrap_or_default())
}

pub async fn read(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    open(&app, &id, user).await?;
    settings(&app, &id).await
}

/// Replaces all settings. Only the list of models stays when it is not given.
pub async fn update(State(app): State<Shared>, User(user): User, Path(id): One, body: Json) -> Answer {
    let found = open(&app, &id, user).await?;
    if !found.can_manage() {
        return fail(403, "Only an owner or admin can change AI settings");
    }
    let body = UPDATE.parse(&body.value()?).or_else(|issues| {
        refuse(400, json!({ "error": "Invalid payload", "issues": issues }))
    })?;
    let number = |name: &str| body[name].as_i64();
    let budgets = ["budgetTokens", "perUserBudgetTokens"].map(number);
    if number("budgetWindowSec").is_some() && budgets == [None; 2] {
        return fail(400, "budgetWindowSec requires a budgetTokens or perUserBudgetTokens value");
    }
    let small = ["budgetWindowSec", "maxInputTokens", "maxOutputTokens", "maxTurnsPerSession"];
    if small.into_iter().filter_map(number).any(|number| number > i32::MAX.into()) {
        return fail(400, "A number is too large");
    }
    let field = |name: &str| body[name].as_str();
    if let Some(provider) = field("embeddingProviderId") {
        // Another workspace pays for its own.
        const QUERY: &str = "SELECT id FROM ai_providers WHERE id = $1 AND workspace_id = $2";
        if app.db.one(QUERY, params![provider, found.workspace()]).await?.is_none() {
            return fail(400, "The AI provider is not in this workspace");
        }
    }
    const QUERY: &str = "
        INSERT INTO project_ai_settings AS old (project_id, workspace_id, enabled, default_model, model_allowlist,
          budget_tokens, budget_window_sec, per_user_budget_tokens, max_input_tokens, max_output_tokens,
          max_turns_per_session, system_prompt, embedding_model, embedding_provider_id, thinking_visibility,
          system_prompt_override, chat_model_override, embedding_model_override, updated_by)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19)
        ON CONFLICT (project_id) DO UPDATE SET enabled = $3, default_model = $4,
          model_allowlist = CASE WHEN $20 THEN $5 ELSE old.model_allowlist END,
          budget_tokens = $6, budget_window_sec = $7, per_user_budget_tokens = $8, max_input_tokens = $9,
          max_output_tokens = $10, max_turns_per_session = $11, system_prompt = $12, embedding_model = $13,
          embedding_provider_id = $14, thinking_visibility = $15, system_prompt_override = $16,
          chat_model_override = $17, embedding_model_override = $18, updated_by = $19, updated_at = now()";
    let models = body.get("modelAllowlist");
    let values = params![
        &id, found.workspace(), body["enabled"].as_bool().unwrap_or(true), field("defaultModel"),
        models.filter(|models| models.is_array()).map(db::json), budgets[0], number("budgetWindowSec"), budgets[1],
        number("maxInputTokens"), number("maxOutputTokens"), number("maxTurnsPerSession"), field("systemPrompt"),
        field("embeddingModel"), field("embeddingProviderId"), field("thinkingVisibility").unwrap_or("hide"),
        field("systemPromptOverride"), field("chatModelOverride"), field("embeddingModelOverride"), user,
        models.is_some(),
    ];
    app.db.all(QUERY, values).await?;
    settings(&app, &id).await
}

/// What counts for the budget.
pub async fn window(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    open(&app, &id, user).await?;
    const QUERY: &str = "
        SELECT max(seconds) AS \"windowSec\", coalesce(sum(total_tokens), 0)::float8 AS \"tokensUsed\",
          count(l.id)::int AS \"requestCount\", coalesce(sum(estimated_cost_usd), 0)::float8 AS \"costUsd\"
        FROM (SELECT coalesce((SELECT budget_window_sec FROM project_ai_settings WHERE project_id = $1), 2592000) AS seconds) s
        LEFT JOIN ai_usage_log l
          ON l.project_id = $1 AND l.is_runtime AND l.created_at >= now() - make_interval(secs => seconds)";
    data(app.db.one(QUERY, params![&id]).await?.unwrap_or_default())
}

macro_rules! recent {
    () => {
        " FROM ai_usage_log WHERE project_id = $1 AND created_at >= CASE $2::text
            WHEN 'today' THEN date_trunc('day', now()) WHEN '7d' THEN now() - interval '7 days'
            WHEN '30d' THEN now() - interval '30 days' ELSE '-infinity' END"
    };
}

fn period(asked: &HashMap<String, String>) -> &'static str {
    let given = asked.get("period").map(|period| period.to_lowercase()).unwrap_or_default();
    ["today", "7d", "all"].into_iter().find(|period| *period == given).unwrap_or("30d")
}

pub async fn usage(State(app): State<Shared>, User(user): User, Path(id): One, Query(asked): Asked) -> Answer {
    open(&app, &id, user).await?;
    let period = period(&asked);
    const MODELS: &str = concat!(
        "SELECT coalesce(model, '(unknown)') AS model, count(*)::int AS \"requestCount\",
           coalesce(sum(total_tokens), 0)::float8 AS \"totalTokens\"",
        recent!(),
        " GROUP BY 1 ORDER BY count(*) DESC, 3 DESC LIMIT 10"
    );
    const SUMS: &str = concat!(
        "SELECT coalesce(mode, 'unknown') AS mode, grouping(coalesce(mode, 'unknown')) = 1 AS sum,
           coalesce(sum(prompt_tokens), 0)::float8 AS \"promptTokens\",
           coalesce(sum(completion_tokens), 0)::float8 AS \"completionTokens\",
           coalesce(sum(total_tokens), 0)::float8 AS \"totalTokens\", count(*)::int AS \"requestCount\",
           coalesce(sum(estimated_cost_usd), 0)::float8 AS \"costUsd\"",
        recent!(),
        " GROUP BY ROLLUP (coalesce(mode, 'unknown')) ORDER BY 1"
    );
    let models = app.db.all(MODELS, params![&id, period]).await?;
    let (mut modes, mut totals) = (Map::new(), json!({}));
    for mut row in app.db.all(SUMS, params![&id, period]).await? {
        let Some(fields) = row.as_object_mut() else { continue };
        let (mode, all) = (fields.shift_remove("mode"), fields.shift_remove("sum"));
        if all == Some(true.into()) {
            totals = json!({ "tokens": row["totalTokens"], "requests": row["requestCount"], "costUsd": row["costUsd"] });
        } else if let Some(mode) = mode.as_ref().and_then(Value::as_str) {
            modes.insert(mode.into(), row);
        }
    }
    data(json!({ "period": period, "totals": totals, "byMode": modes, "topModels": models }))
}

/// The last 50,000 requests as CSV, which Postgres writes. A spreadsheet must
/// not take a text for a formula.
pub async fn export(State(app): State<Shared>, User(user): User, Path(id): One, Query(asked): Asked) -> Answer {
    let found = open(&app, &id, user).await?;
    let period = period(&asked);
    macro_rules! text {
        ($name:literal) => {
            concat!("CASE WHEN ", $name, " ~ '^[-=+@\\t\\r]' OR ", $name, " ~ '[,\"\\n\\r]' THEN
               '\"' || CASE WHEN ", $name, " ~ '^[-=+@\\t\\r]' THEN '''' ELSE '' END || replace(", $name, ", '\"', '\"\"') || '\"'
               ELSE ", $name, " END")
        };
    }
    const QUERY: &str = concat!(
        "SELECT string_agg(array_to_string(ARRAY[
           to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"'), ",
        text!("mode"), ", ", text!("model"), ", ", text!("provider"),
        ", prompt_tokens::text, completion_tokens::text, total_tokens::text, embed_dims::text, duration_ms::text,
           estimated_cost_usd::text, ", text!("app_user_id"), "], ',', '') || E'\\n', '' ORDER BY created_at DESC) AS lines
         FROM (SELECT *", recent!(), " ORDER BY created_at DESC LIMIT 50000) recent"
    );
    let rows = app.db.one(QUERY, params![&id, period]).await?.unwrap_or_default();
    let head = "created_at,mode,model,provider,prompt_tokens,completion_tokens,total_tokens,embed_dims,duration_ms,\
                estimated_cost_usd,app_user_id\n";
    let project = found.project["id"].as_str().unwrap_or_default();
    let headers = [
        (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_owned()),
        (header::CONTENT_DISPOSITION, format!("attachment; filename=\"ai-usage-{project}-{period}.csv\"")),
    ];
    Ok((headers, [head, rows["lines"].as_str().unwrap_or_default()].concat()).into_response())
}
