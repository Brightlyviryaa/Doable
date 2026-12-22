//! Services with AI models that a workspace, or one of its members, has a key
//! for.

use std::{collections::HashMap, sync::LazyLock};

use aws_lc_rs::digest::{SHA256, digest};
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    ai_settings::{SCOPES, check_owner, check_reader, check_scope, list_accounts, without_secrets},
    check_admin, check_member,
};
use crate::{
    Shared,
    db::{iso, json as jsonb},
    http::{Answer, Failure, Json, User, answer, data, fail},
    params,
    providers::{CATALOG, Check, Service, preset, preset_models},
    zod::{self, Rule, Schema, object, one_of, text},
};

const KINDS: &[&str] = &["openai", "azure", "anthropic"];
const MISSING: &str = "Provider not found";

static NEW: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("label", text().min(1).max(100)),
        ("providerType", one_of(KINDS)),
        ("baseUrl", text().rule(Rule::Url)),
        ("apiKey", text().optional()),
        ("bearerToken", text().optional()),
        ("azureApiVersion", text().optional()),
        ("presetId", text().optional()),
        ("scope", one_of(SCOPES).default("user")),
    ])
});
static CHANGE: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("label", text().min(1).max(100).optional()),
        ("baseUrl", text().rule(Rule::Url).optional()),
        ("apiKey", text().optional()),
        ("bearerToken", text().optional()),
        ("azureApiVersion", text().optional()),
        ("scope", one_of(SCOPES).optional()),
    ])
});
static TRIAL: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("type", one_of(KINDS)),
        ("baseUrl", text().rule(Rule::Url)),
        ("apiKey", text().optional()),
        ("bearerToken", text().optional()),
        ("azure", object([("apiVersion", text().optional())]).optional()),
        ("presetId", text().optional()),
    ])
});
/// The answer, and a name for this version of it.
static LISTED: LazyLock<(String, String)> = LazyLock::new(|| {
    let body = json!({ "data": *CATALOG }).to_string();
    let hash = hex::encode(&digest(&SHA256, body.as_bytes()).as_ref()[..8]);
    (body, format!("\"catalog-{}-{hash}\"", CATALOG.len()))
});

pub async fn catalog(User(_): User, headers: HeaderMap) -> Answer {
    let (body, tag) = &*LISTED;
    if headers.get(header::IF_NONE_MATCH).is_some_and(|known| known == tag) {
        return Ok(StatusCode::NOT_MODIFIED.into_response());
    }
    let headers = [
        (header::CONTENT_TYPE, "application/json"),
        (header::ETAG, tag),
        // To be asked for each time, which mostly has a short answer.
        (header::CACHE_CONTROL, "no-cache"),
    ];
    Ok((headers, body.as_str()).into_response())
}

pub async fn try_out(State(app): State<Shared>, User(_): User, body: Json) -> Answer {
    let body = body.validated(&TRIAL)?;
    let service = Service {
        kind: body["type"].as_str().unwrap_or_default(),
        url: body["baseUrl"].as_str().unwrap_or_default(),
        key: body["apiKey"].as_str(),
        bearer: body["bearerToken"].as_str(),
        version: body["azure"]["apiVersion"].as_str(),
        preset: preset(body["presetId"].as_str()),
    };
    let check = app.ai.check(&service).await;
    let result = json!({ "ok": check.ok, "latencyMs": check.latency });
    data(with_outcome(result, check))
}

/// Leaves out what there is not.
fn with_outcome(mut result: Value, check: Check) -> Value {
    if let Some(error) = check.error {
        result["error"] = error.into();
    }
    if !check.models.is_empty() {
        result["models"] = check.models.into();
    }
    result
}

/// Those of the workspace, and those of the user.
pub(super) async fn list_providers(app: &Shared, workspace: &str, user: Option<Uuid>) -> Result<Vec<Value>, Failure> {
    const QUERY: &str = "
        SELECT id, workspace_id, label, provider_type, base_url, azure_api_version, wire_api, is_valid, added_by,
          created_at, updated_at, preset_id, supports_tools, supports_vision, supports_mcp, last_health_check,
          health_status, health_latency_ms, display_order, models_cache, default_timeout_ms, scope, owner_user_id
        FROM ai_providers
        WHERE workspace_id = $1 AND (scope = 'workspace' OR owner_user_id = $2)
        ORDER BY scope, display_order, created_at";
    Ok(app.db.all(QUERY, params![workspace, user]).await?)
}

pub async fn list(
    State(app): State<Shared>,
    User(user): User,
    Path(workspace): Path<String>,
    Query(asked): Query<HashMap<String, String>>,
) -> Answer {
    check_reader(&app, &workspace, user, &asked).await?;
    data(list_providers(&app, &workspace, Some(user)).await?)
}

/// What can be chosen from.
pub async fn available(State(app): State<Shared>, User(user): User, Path(workspace): Path<String>) -> Answer {
    check_member(&app, &workspace, user).await?;
    let account = |row: &Value| {
        json!({
            "id": row["id"], "label": row["label"], "githubLogin": row["github_login"],
            "isValid": row["is_valid"], "scope": row["scope"],
        })
    };
    let provider = |row: &Value| {
        json!({
            "id": row["id"], "label": row["label"], "providerType": row["provider_type"],
            "isValid": row["is_valid"], "scope": row["scope"],
        })
    };
    let accounts = list_accounts(&app, &workspace, Some(user)).await?;
    let providers = list_providers(&app, &workspace, Some(user)).await?;
    data(json!({
        "copilotAccounts": accounts.iter().map(account).collect::<Vec<_>>(),
        "providers": providers.iter().map(provider).collect::<Vec<_>>(),
    }))
}

/// Remembers the models. Without them the provider still works.
async fn keep_models(app: &Shared, provider: &str, models: &[Value]) {
    const QUERY: &str = "
        INSERT INTO ai_provider_models
          (provider_id, model_id, display_name, context_window, supports_tools, supports_vision)
        SELECT DISTINCT ON (id) $1::uuid, id, name, \"contextWindow\",
          coalesce((capabilities->>'tools')::boolean, true), coalesce((capabilities->>'vision')::boolean, false)
        FROM jsonb_to_recordset($2) AS model (id text, name text, \"contextWindow\" int, capabilities jsonb)
        ON CONFLICT (provider_id, model_id) DO UPDATE SET
          display_name = EXCLUDED.display_name, context_window = EXCLUDED.context_window,
          supports_tools = EXCLUDED.supports_tools, supports_vision = EXCLUDED.supports_vision";
    if let Err(error) = app.db.all(QUERY, params![provider, jsonb(&json!(models))]).await {
        tracing::warn!("could not keep the models of a provider: {error:#}");
    }
}

async fn cache_models(app: &Shared, provider: &str, models: &[Value]) {
    const QUERY: &str = "UPDATE ai_providers SET models_cache = $2 WHERE id = $1";
    let cache = json!({ "models": models, "discoveredAt": iso(chrono::Utc::now()) });
    if let Err(error) = app.db.all(QUERY, params![provider, jsonb(&cache)]).await {
        tracing::warn!("could not keep the models of a provider: {error:#}");
    }
    keep_models(app, provider, models).await;
}

pub async fn add(State(app): State<Shared>, User(user): User, Path(workspace): Path<String>, body: Json) -> Answer {
    let body = body.validated(&NEW)?;
    let owner = check_scope(&app, &workspace, user, &body["scope"]).await?;
    const QUERY: &str = "
        INSERT INTO ai_providers (workspace_id, label, provider_type, base_url, encrypted_api_key,
          encrypted_bearer_token, azure_api_version, preset_id, scope, added_by, owner_user_id)
        VALUES ($1, $2, $3, $4, pgp_sym_encrypt(nullif($5, ''), $11)::text,
          pgp_sym_encrypt(nullif($6, ''), $11)::text, $7, $8, $9, $10, $12)
        RETURNING *";
    let text = |name: &str| body[name].as_str();
    let values = params![
        workspace, text("label"), text("providerType"), text("baseUrl"), text("apiKey"), text("bearerToken"),
        text("azureApiVersion"), text("presetId"), text("scope"), user, &app.ai.passphrase, owner,
    ];
    let row = app.db.one(QUERY, values).await?.unwrap_or_default();
    if let (Some(preset), Some(id)) = (preset(text("presetId")), row["id"].as_str()) {
        keep_models(&app, id, &preset_models(preset)).await;
    }
    answer(201, json!({ "data": without_secrets(row) }))
}

/// Checks that a user may change a provider. Answers whether it is personal.
async fn find(app: &Shared, workspace: &str, id: &str, user: Uuid) -> Result<bool, Failure> {
    const QUERY: &str = "SELECT workspace_id, scope, owner_user_id FROM ai_providers WHERE id = $1";
    let row = if zod::is_uuid(id) { app.db.one(QUERY, params![id]).await? } else { None };
    check_owner(app, workspace, user, row.as_ref(), MISSING).await?;
    Ok(row.is_some_and(|row| row["scope"] == "user"))
}

pub async fn update(
    State(app): State<Shared>,
    User(user): User,
    Path((workspace, id)): Path<(String, String)>,
    body: Json,
) -> Answer {
    let body = body.validated(&CHANGE)?;
    let personal = find(&app, &workspace, &id, user).await?;
    let text = |name: &str| body[name].as_str();
    let scope = text("scope").filter(|scope| (*scope == "user") != personal);
    if let Some(scope) = scope {
        // It gives a key to everyone, or takes it from them.
        check_admin(&app, &workspace, user).await?;
        const USED: &str = "
            SELECT workspace_id FROM workspace_ai_settings WHERE workspace_id = $1
              AND $2::uuid IN (default_provider_id, suggestion_provider_id, enforced_provider_id)";
        if scope == "user" && app.db.one(USED, params![&workspace, &id]).await?.is_some() {
            return fail(
                409,
                "This provider is set as a workspace default. Change the workspace default before making it personal.",
            );
        }
    }
    const QUERY: &str = "
        UPDATE ai_providers SET label = coalesce($2, label), base_url = coalesce($3, base_url),
          encrypted_api_key = coalesce(pgp_sym_encrypt($4, $9)::text, encrypted_api_key),
          encrypted_bearer_token = coalesce(pgp_sym_encrypt($5, $9)::text, encrypted_bearer_token),
          azure_api_version = coalesce($6, azure_api_version),
          scope = coalesce($7::ai_account_scope, scope),
          owner_user_id = CASE $7::ai_account_scope WHEN 'user' THEN $8 WHEN 'workspace' THEN NULL ELSE owner_user_id END
        WHERE id = $1 RETURNING *";
    let values = params![
        &id, text("label"), text("baseUrl"), text("apiKey"), text("bearerToken"), text("azureApiVersion"), scope,
        user, &app.ai.passphrase,
    ];
    match app.db.one(QUERY, values).await? {
        Some(row) => data(without_secrets(row)),
        None => fail(404, MISSING),
    }
}

pub async fn remove(
    State(app): State<Shared>,
    User(user): User,
    Path((workspace, id)): Path<(String, String)>,
) -> Answer {
    find(&app, &workspace, &id, user).await?;
    // Postgres forgets the provider where it was chosen, but not its model.
    const SETTINGS: &str = "
        UPDATE workspace_ai_settings SET
          default_provider_model = CASE WHEN default_provider_id = $1 THEN NULL ELSE default_provider_model END,
          suggestion_provider_model = CASE WHEN suggestion_provider_id = $1 THEN NULL ELSE suggestion_provider_model END,
          enforced_model = CASE WHEN enforced_provider_id = $1 THEN NULL ELSE enforced_model END
        WHERE $1 IN (default_provider_id, suggestion_provider_id, enforced_provider_id)";
    const CHOICES: &str = "
        UPDATE user_ai_preferences SET
          provider_model = CASE WHEN provider_id = $1 THEN NULL ELSE provider_model END,
          suggestion_provider_model = CASE WHEN suggestion_provider_id = $1 THEN NULL ELSE suggestion_provider_model END
        WHERE $1 IN (provider_id, suggestion_provider_id)";
    const REMOVE: &str = "DELETE FROM ai_providers WHERE id = $1";
    let provider = id.parse::<Uuid>()?;
    let mut client = app.db.pool().get().await?;
    let change = client.transaction().await?;
    for query in [SETTINGS, CHOICES, REMOVE] {
        let statement = change.prepare_cached(query).await?;
        change.execute(&statement, &[&provider]).await?;
    }
    change.commit().await?;
    data(json!({ "id": id, "deleted": true }))
}

/// A provider with its keys, to call it.
async fn open(app: &Shared, id: &str) -> Result<Value, Failure> {
    const QUERY: &str = "
        SELECT provider_type, base_url, azure_api_version, preset_id,
          pgp_sym_decrypt(encrypted_api_key::bytea, $2) AS key,
          pgp_sym_decrypt(encrypted_bearer_token::bytea, $2) AS bearer
        FROM ai_providers WHERE id = $1";
    match app.db.one(QUERY, params![id, &app.ai.passphrase]).await? {
        Some(row) => Ok(row),
        None => fail(404, MISSING),
    }
}

pub(crate) fn service(row: &Value) -> Service<'_> {
    Service {
        kind: row["provider_type"].as_str().unwrap_or_default(),
        url: row["base_url"].as_str().unwrap_or_default(),
        key: row["key"].as_str(),
        bearer: row["bearer"].as_str(),
        version: row["azure_api_version"].as_str(),
        preset: preset(row["preset_id"].as_str()),
    }
}

pub async fn check(
    State(app): State<Shared>,
    User(user): User,
    Path((workspace, id)): Path<(String, String)>,
) -> Answer {
    find(&app, &workspace, &id, user).await?;
    let row = open(&app, &id).await?;
    let check = app.ai.check(&service(&row)).await;
    let health = match () {
        () if check.ok => "healthy",
        () if check.busy => "degraded",
        () => "down",
    };
    const QUERY: &str = "
        UPDATE ai_providers SET health_status = $2, health_latency_ms = $3, last_health_check = now(), is_valid = $4
        WHERE id = $1";
    app.db.all(QUERY, params![&id, health, check.latency as i64, check.ok]).await?;
    if !check.models.is_empty() {
        cache_models(&app, &id, &check.models).await;
    }
    let result = json!({ "valid": check.ok, "latencyMs": check.latency, "healthStatus": health });
    data(with_outcome(result, check))
}

pub async fn discover(
    State(app): State<Shared>,
    User(user): User,
    Path((workspace, id)): Path<(String, String)>,
) -> Answer {
    find(&app, &workspace, &id, user).await?;
    let row = open(&app, &id).await?;
    let models = app.ai.models(&service(&row)).await;
    cache_models(&app, &id, &models).await;
    data(models)
}

pub async fn models(
    State(app): State<Shared>,
    User(user): User,
    Path((workspace, id)): Path<(String, String)>,
) -> Answer {
    check_member(&app, &workspace, user).await?;
    const PROVIDER: &str = "
        SELECT models_cache->>'discoveredAt' AS cached FROM ai_providers
        WHERE id = $1 AND workspace_id = $2 AND (scope = 'workspace' OR owner_user_id = $3)";
    let provider = params![&id, workspace, user];
    let provider = if zod::is_uuid(&id) { app.db.one(PROVIDER, provider).await? } else { None };
    let Some(provider) = provider else { return fail(404, MISSING) };
    const QUERY: &str = "
        SELECT model_id AS id, display_name AS name, is_enabled AS \"isEnabled\", context_window AS \"contextWindow\",
          supports_tools AS \"supportsTools\", supports_vision AS \"supportsVision\", display_order AS \"displayOrder\"
        FROM ai_provider_models WHERE provider_id = $1 ORDER BY display_order, model_id";
    let models = app.db.all(QUERY, params![&id]).await?;
    data(json!({ "models": models, "cachedAt": provider["cached"] }))
}
