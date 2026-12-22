//! For admins of the platform: the AI that users get, and requests of apps
//! that looked like abuse.

use std::{collections::HashMap, sync::LazyLock};

use axum::extract::{Path, Query, State};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{
    ai_providers::list_providers,
    ai_settings::{choices_to_copy, forget_choices, list_accounts, save_choices, save_defaults},
    whole_number,
};
use crate::{
    Shared,
    http::{Answer, Failure, Json, PlatformAdmin, answer, data, fail},
    params,
    plans::PLANS,
    zod::{self, Bool, Schema, list, object, one_of, text, uuid},
};

const NO_WORKSPACE: &str = "Target user has no workspace";

static CHOICE: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("source", one_of(&["copilot", "custom"]).optional()),
        ("copilotAccountId", uuid().nullish()),
        ("copilotModel", text().max(100).nullish()),
        ("providerId", uuid().nullish()),
        ("providerModel", text().max(100).nullish()),
    ])
});
static COPY: LazyLock<Schema> = LazyLock::new(|| object([("targetUserIds", list(uuid()).min(1).max(100))]));
static APPLY: LazyLock<Schema> =
    LazyLock::new(|| object([("plan", one_of(PLANS)), ("overwrite", Bool.default(false))]));

/// The first workspace that a user owns.
async fn owned(app: &Shared, user: &str) -> Result<Option<String>, Failure> {
    if !zod::is_uuid(user) {
        return Ok(None);
    }
    const QUERY: &str = "
        SELECT workspaces.id FROM workspaces JOIN workspace_members member ON member.workspace_id = workspaces.id
        WHERE member.user_id = $1 AND member.role = 'owner' ORDER BY workspaces.created_at LIMIT 1";
    let row = app.db.one(QUERY, params![user]).await?;
    Ok(row.and_then(|row| row["id"].as_str().map(str::to_owned)))
}

pub async fn list_users(State(app): State<Shared>, PlatformAdmin(me): PlatformAdmin) -> Answer {
    // What someone has for themselves is only shown to be theirs.
    const QUERY: &str = "
        SELECT users.id AS user_id, users.email, users.display_name, users.avatar_url, users.is_platform_admin,
          users.platform_role, own.role, own.workspace_plan, chosen.source,
          CASE WHEN account.scope = 'user' THEN NULL ELSE chosen.copilot_account_id END AS copilot_account_id,
          CASE WHEN account.scope = 'user' THEN NULL ELSE account.label END AS copilot_account_label,
          account.scope AS copilot_account_scope, chosen.copilot_model,
          CASE WHEN provider.scope = 'user' THEN NULL ELSE chosen.provider_id END AS provider_id,
          CASE WHEN provider.scope = 'user' THEN NULL ELSE provider.label END AS provider_label,
          CASE WHEN provider.scope = 'user' THEN NULL ELSE provider.provider_type::text END AS provider_type,
          provider.scope AS provider_scope, chosen.provider_model, chosen.model,
          chosen.updated_at AS preference_updated_at, balance.daily_credits, balance.daily_credits_used,
          balance.monthly_credits, balance.monthly_credits_used, balance.rollover_credits, ai.enforce_ai,
          ai.enforced_model, ai.default_source, ai.default_copilot_model, ai.default_provider_model,
          ai.default_copilot_account_id AS ws_default_copilot_account_id,
          ai.default_provider_id AS ws_default_provider_id
        FROM users
        LEFT JOIN LATERAL (
          SELECT member.workspace_id, member.role, workspaces.plan AS workspace_plan
          FROM workspace_members member JOIN workspaces ON workspaces.id = member.workspace_id
          WHERE member.user_id = users.id AND member.role = 'owner' ORDER BY workspaces.created_at LIMIT 1
        ) own ON true
        LEFT JOIN user_ai_preferences chosen
          ON chosen.workspace_id = own.workspace_id AND chosen.user_id = users.id
        LEFT JOIN github_copilot_accounts account ON account.id = chosen.copilot_account_id
        LEFT JOIN ai_providers provider ON provider.id = chosen.provider_id
        LEFT JOIN credit_balances balance ON balance.user_id = users.id AND balance.workspace_id = own.workspace_id
        LEFT JOIN workspace_ai_settings ai ON ai.workspace_id = own.workspace_id
        ORDER BY users.created_at";
    let users = app.db.all(QUERY, &[]).await?;
    let workspace = owned(&app, &me.to_string()).await?;
    let (mut accounts, mut providers) = (Vec::new(), Vec::new());
    if let Some(workspace) = &workspace {
        accounts = list_accounts(&app, workspace, None).await?;
        providers = list_providers(&app, workspace, None).await?;
    }
    answer(200, json!({ "data": users, "workspaceId": workspace, "accounts": accounts, "providers": providers }))
}

/// Copies the account and the provider of a choice into a workspace. Returns the
/// choice with the copies.
pub async fn copy_ai(
    app: &Shared,
    by: Uuid,
    workspace: &str,
    choice: &Map<String, Value>,
) -> Result<Map<String, Value>, Failure> {
    // Keys stay as they are: all have the same password.
    const ACCOUNT: &str = "
        INSERT INTO github_copilot_accounts
          (workspace_id, label, github_login, github_id, encrypted_token, is_valid, added_by)
        SELECT $2, label, github_login, github_id, encrypted_token, is_valid, $3
        FROM github_copilot_accounts WHERE id = $1
        ON CONFLICT (workspace_id, github_login) WHERE scope = 'workspace' DO UPDATE SET
          label = EXCLUDED.label, encrypted_token = EXCLUDED.encrypted_token, is_valid = EXCLUDED.is_valid
        RETURNING id";
    const PROVIDER: &str = "
        WITH source AS (SELECT * FROM ai_providers WHERE id = $1),
        known AS (
          SELECT provider.id FROM ai_providers provider, source
          WHERE provider.workspace_id = $2 AND provider.scope = 'workspace'
            AND provider.provider_type = source.provider_type AND provider.base_url = source.base_url
          ORDER BY provider.id = source.id DESC, provider.created_at LIMIT 1
        ),
        updated AS (
          UPDATE ai_providers SET label = source.label, is_valid = source.is_valid,
            encrypted_api_key = source.encrypted_api_key, encrypted_bearer_token = source.encrypted_bearer_token
          FROM source, known WHERE ai_providers.id = known.id
          RETURNING ai_providers.id
        ),
        added AS (
          INSERT INTO ai_providers (workspace_id, label, provider_type, base_url, encrypted_api_key,
            encrypted_bearer_token, azure_api_version, wire_api, preset_id, is_valid, added_by)
          SELECT $2, label, provider_type, base_url, encrypted_api_key, encrypted_bearer_token, azure_api_version,
            wire_api, preset_id, is_valid, $3
          FROM source WHERE NOT EXISTS (SELECT FROM known)
          RETURNING id
        )
        SELECT id FROM updated UNION ALL SELECT id FROM added";
    let mut local = choice.clone();
    for (name, query) in [("copilot_account_id", ACCOUNT), ("provider_id", PROVIDER)] {
        let copy = match choice.get(name).and_then(Value::as_str) {
            Some(id) => app.db.one(query, params![id, workspace, by]).await?,
            None => None,
        };
        local.insert(name.into(), copy.map(|copy| copy["id"].clone()).unwrap_or_default());
    }
    Ok(local)
}

/// Gives a workspace what was chosen, and makes it the choice of a user there and
/// the workspace's default.
async fn allocate(
    app: &Shared,
    admin: Uuid,
    user: &str,
    workspace: &str,
    choice: &Map<String, Value>,
) -> Result<(), Failure> {
    let local = copy_ai(app, admin, workspace, choice).await?;
    save_choices(app, workspace, &[user], local.clone()).await?;
    let defaults = local.into_iter().map(|(name, value)| (format!("default_{name}"), value)).collect();
    save_defaults(app, workspace, admin, defaults).await?;
    Ok(())
}

/// The choice in a body, without the model of the other source.
fn chosen(body: &Value) -> Map<String, Value> {
    let custom = match body["source"].as_str() {
        Some(source) => source == "custom",
        None => body["providerId"].is_string(),
    };
    let only = |wanted: bool, name: &str| if wanted { body[name].clone() } else { Value::Null };
    let fields = [
        ("source", if custom { "custom" } else { "copilot" }.into()),
        ("copilot_account_id", body["copilotAccountId"].clone()),
        ("copilot_model", only(!custom, "copilotModel")),
        ("provider_id", body["providerId"].clone()),
        ("provider_model", only(custom, "providerModel")),
    ];
    fields.into_iter().map(|(name, value)| (name.to_owned(), value)).collect()
}

pub async fn set_user(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    Path(user): Path<String>,
    body: Json,
) -> Answer {
    let body = body.flat(&CHOICE)?;
    let Some(workspace) = owned(&app, &user).await? else { return fail(400, NO_WORKSPACE) };
    allocate(&app, me, &user, &workspace, &chosen(&body)).await?;
    data(json!({ "ok": true }))
}

pub async fn copy_mine(State(app): State<Shared>, PlatformAdmin(me): PlatformAdmin, body: Json) -> Answer {
    let body = body.flat(&COPY)?;
    let Some(mine) = owned(&app, &me.to_string()).await? else {
        return fail(400, "No workspace found for admin");
    };
    let mut choice = choices_to_copy(&app, &mine, me).await?;
    choice.retain(|name, _| !name.starts_with("suggestion_"));
    let mut updated = 0;
    for user in body["targetUserIds"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if let Some(workspace) = owned(&app, user).await? {
            allocate(&app, me, user, &workspace, &choice).await?;
            updated += 1;
        }
    }
    data(json!({ "updated": updated }))
}

pub async fn reset_user(
    State(app): State<Shared>,
    PlatformAdmin(_): PlatformAdmin,
    Path(user): Path<String>,
) -> Answer {
    let Some(workspace) = owned(&app, &user).await? else { return fail(400, NO_WORKSPACE) };
    forget_choices(&app, &workspace, &user).await?;
    data(json!({ "userId": user, "reset": true }))
}

pub async fn plan_defaults(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    const QUERY: &str = "
        SELECT defaults.*, account.label AS copilot_account_label, account.github_login AS copilot_github_login,
          provider.label AS provider_label, provider.provider_type
        FROM platform_ai_defaults defaults
        LEFT JOIN github_copilot_accounts account ON account.id = defaults.copilot_account_id
        LEFT JOIN ai_providers provider ON provider.id = defaults.provider_id
        ORDER BY array_position('{free,pro,business,enterprise}', defaults.plan)";
    data(app.db.all(QUERY, &[]).await?)
}

pub async fn set_plan_default(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    Path(plan): Path<String>,
    body: Json,
) -> Answer {
    if !PLANS.contains(&plan.as_str()) {
        return fail(400, "Invalid plan tier");
    }
    let mut choice = chosen(&body.flat(&CHOICE)?);
    let other = if choice["source"] == "custom" { "copilot_account_id" } else { "provider_id" };
    choice.insert(other.into(), Value::Null);
    const QUERY: &str = "
        INSERT INTO platform_ai_defaults
          (plan, source, copilot_account_id, copilot_model, provider_id, provider_model, updated_by)
        VALUES ($1, $2, $3, $4, $5, $6, $7)
        ON CONFLICT (plan) DO UPDATE SET source = EXCLUDED.source, copilot_account_id = EXCLUDED.copilot_account_id,
          copilot_model = EXCLUDED.copilot_model, provider_id = EXCLUDED.provider_id,
          provider_model = EXCLUDED.provider_model, updated_by = EXCLUDED.updated_by, updated_at = now()
        RETURNING *";
    let text = |name: &str| choice[name].as_str();
    let values = params![
        plan, text("source"), text("copilot_account_id"), text("copilot_model"), text("provider_id"),
        text("provider_model"), me,
    ];
    data(app.db.one(QUERY, values).await?)
}

pub async fn apply_plan_default(State(app): State<Shared>, PlatformAdmin(me): PlatformAdmin, body: Json) -> Answer {
    let body = body.flat(&APPLY)?;
    let plan = body["plan"].as_str().unwrap_or_default();
    const DEFAULT: &str = "
        SELECT source, copilot_account_id, copilot_model, provider_id, provider_model FROM platform_ai_defaults
        WHERE plan = $1 AND (copilot_account_id IS NOT NULL OR provider_id IS NOT NULL)";
    let Some(Value::Object(choice)) = app.db.one(DEFAULT, params![plan]).await? else {
        return fail(400, &format!("No platform AI default configured for plan '{plan}'"));
    };
    const WORKSPACES: &str = "
        SELECT workspaces.id, owner_id,
          default_copilot_account_id IS NOT NULL OR default_provider_id IS NOT NULL AS has_ai
        FROM workspaces LEFT JOIN workspace_ai_settings ai ON ai.workspace_id = workspaces.id
        WHERE plan = $1";
    let workspaces = app.db.all(WORKSPACES, params![plan]).await?;
    let mut updated = 0;
    for workspace in &workspaces {
        if workspace["has_ai"] == true && body["overwrite"] == false {
            continue;
        }
        let text = |name: &str| workspace[name].as_str().unwrap_or_default();
        allocate(&app, me, text("owner_id"), text("id"), &choice).await?;
        updated += 1;
    }
    data(json!({ "plan": plan, "total": workspaces.len(), "updated": updated }))
}

pub async fn abuse(
    State(app): State<Shared>,
    PlatformAdmin(_): PlatformAdmin,
    Query(asked): Query<HashMap<String, String>>,
) -> Answer {
    let number = |name: &str| asked.get(name).and_then(|text| whole_number(text));
    let limit = number("limit").unwrap_or(50).clamp(1, 200);
    let offset = number("offset").unwrap_or(0).max(0);
    const QUERY: &str = "
        SELECT id, project_id AS \"projectId\", workspace_id AS \"workspaceId\", user_id AS \"userId\",
          app_user_id AS \"appUserId\", mode, model, total_tokens AS \"totalTokens\",
          estimated_cost_usd::float8 AS \"estimatedCostUsd\", duration_ms AS \"durationMs\", created_at AS \"createdAt\"
        FROM ai_usage_log WHERE is_flagged_abuse ORDER BY created_at DESC LIMIT $1 OFFSET $2";
    const COUNT: &str = "SELECT count(*)::float8 AS total FROM ai_usage_log WHERE is_flagged_abuse";
    let rows = app.db.all(QUERY, params![limit, offset]).await?;
    let total = app.db.one(COUNT, &[]).await?.unwrap_or_default();
    answer(200, json!({ "data": rows, "meta": { "total": total["total"], "limit": limit, "offset": offset } }))
}
