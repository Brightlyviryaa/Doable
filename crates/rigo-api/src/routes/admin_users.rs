//! For admins of the platform: its users, their roles, plans and credits.

use std::{collections::HashMap, sync::LazyLock};

use axum::extract::{Path, Query, State};
use serde_json::{Value, json};
use uuid::Uuid;

use super::whole_number;
use crate::{
    Shared, credits,
    db::array,
    http::{Answer, Failure, Json, PlatformAdmin, answer, fail},
    params,
    plans::{PLANS, limits},
    zod::{Bool, Schema, list, object, one_of, uuid},
};

pub const ROLES: &[&str] = &["viewer", "member", "admin", "owner"];
const NO_WORKSPACE: &str = "User has no workspace";

fn whole(min: f64, max: f64) -> Schema {
    Schema::Number { whole: true, min: Some(min), max: Some(max) }
}

static ADMIN: LazyLock<Schema> = LazyLock::new(|| object([("isPlatformAdmin", Bool)]));
static ROLE: LazyLock<Schema> = LazyLock::new(|| object([("role", one_of(ROLES))]));
static PLAN: LazyLock<Schema> = LazyLock::new(|| object([("plan", one_of(PLANS))]));
static CREDITS: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("dailyCredits", whole(0.0, 100_000.0).optional()),
        ("monthlyCredits", whole(0.0, 1_000_000.0).optional()),
        ("rolloverCredits", whole(0.0, 1_000_000.0).optional()),
        ("resetUsage", Bool.optional()),
    ])
});
static BULK: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("userIds", list(uuid()).min(1).max(200)),
        ("role", one_of(ROLES).optional()),
        ("plan", one_of(PLANS).optional()),
    ])
});
static PROJECTS: LazyLock<Schema> =
    LazyLock::new(|| object([("maxProjects", whole(1.0, 10_000.0).nullable())]));

fn check_id(user: &str) -> Result<Uuid, Failure> {
    user.parse().or_else(|_| fail(404, "User not found"))
}

pub async fn status(PlatformAdmin(_): PlatformAdmin) -> Answer {
    answer(200, json!({ "admin": true }))
}

pub async fn list_users(
    State(app): State<Shared>,
    PlatformAdmin(_): PlatformAdmin,
    Query(asked): Query<HashMap<String, String>>,
) -> Answer {
    let search: String = asked.get("search").map(|text| text.chars().take(100).collect()).unwrap_or_default();
    let number = |name: &str| asked.get(name).and_then(|text| whole_number(text));
    let limit = number("limit").filter(|limit| *limit != 0).unwrap_or(100).clamp(1, 500);
    let offset = number("offset").unwrap_or(0).max(0);
    // A list as it is, without `data` around it: the web app expects that.
    const QUERY: &str = "
        SELECT u.id, u.email, u.display_name, u.is_platform_admin, u.platform_role, u.created_at,
          w.id AS workspace_id, coalesce(w.plan, 'free') AS plan,
          ai.default_source AS ai_source, ai.default_copilot_model AS model,
          coalesce(credit.daily_credits, 0) AS daily_credits,
          coalesce(credit.monthly_credits, 0) AS monthly_credits,
          coalesce(credit.rollover_credits, 0) AS rollover_credits
        FROM users u
        LEFT JOIN workspaces w ON w.owner_id = u.id
        LEFT JOIN workspace_ai_settings ai ON ai.workspace_id = w.id
        LEFT JOIN credit_balances credit ON credit.workspace_id = w.id AND credit.user_id = u.id
        WHERE $1 = '' OR u.email ILIKE '%' || $1 || '%' OR u.display_name ILIKE '%' || $1 || '%'
        ORDER BY u.created_at DESC, u.id, w.created_at LIMIT $2 OFFSET $3";
    answer(200, app.db.all(QUERY, params![&search, limit, offset]).await?.into())
}

pub async fn set_admin(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    Path(user): Path<String>,
    body: Json,
) -> Answer {
    let body = body.flat(&ADMIN)?;
    let user = check_id(&user)?;
    let admin = body["isPlatformAdmin"] == true;
    if user == me && !admin {
        return fail(400, "Cannot remove your own platform admin access");
    }
    const QUERY: &str = "
        UPDATE users SET is_platform_admin = $2,
          platform_role = CASE WHEN $2 THEN 'admin'::workspace_role ELSE 'member' END
        WHERE id = $1";
    app.db.all(QUERY, params![user, admin]).await?;
    answer(200, json!({ "ok": true }))
}

/// Admins and owners of the platform are the same.
async fn set_roles(app: &Shared, users: &[Uuid], role: &str) -> Result<usize, Failure> {
    const QUERY: &str = "
        UPDATE users SET platform_role = $2, is_platform_admin = $3 WHERE id = ANY($1::uuid[]) RETURNING id";
    let users: Vec<_> = users.iter().map(Uuid::to_string).collect();
    let admin = matches!(role, "admin" | "owner");
    Ok(app.db.all(QUERY, params![array(&users), role, admin]).await?.len())
}

pub async fn set_role(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    Path(user): Path<String>,
    body: Json,
) -> Answer {
    let body = body.flat(&ROLE)?;
    let user = check_id(&user)?;
    if user == me {
        return fail(400, "Cannot change your own platform role");
    }
    set_roles(&app, &[user], body["role"].as_str().unwrap_or_default()).await?;
    answer(200, json!({ "ok": true }))
}

/// Changes all workspaces the users own, and returns the owners with the newest
/// of theirs.
async fn set_plans(app: &Shared, users: &[Uuid], plan: &str) -> Result<Vec<Value>, Failure> {
    let users: Vec<_> = users.iter().map(Uuid::to_string).collect();
    const PLAN: &str = "
        WITH owned AS (
          SELECT DISTINCT ON (m.user_id) m.user_id, w.id FROM workspaces w
          JOIN workspace_members m ON m.workspace_id = w.id AND m.role = 'owner'
          WHERE m.user_id = ANY($1::uuid[]) ORDER BY m.user_id, w.created_at DESC
        ), changed AS (
          UPDATE workspaces SET plan = $2::workspace_plan
          WHERE id IN (
            SELECT workspace_id FROM workspace_members WHERE role = 'owner' AND user_id = ANY($1::uuid[]))
        )
        SELECT * FROM owned";
    // Also when the plan stays the same, which a trigger does not act on.
    const CREDITS: &str = "
        UPDATE credit_balances SET daily_credits = $2, monthly_credits = $3, plan_type = $4
        WHERE workspace_id IN (
          SELECT workspace_id FROM workspace_members WHERE role = 'owner' AND user_id = ANY($1::uuid[]))";
    let owners = app.db.all(PLAN, params![array(&users), plan]).await?;
    let [daily, monthly] = limits(plan).credits();
    app.db.all(CREDITS, params![array(&users), daily, monthly, plan]).await?;
    Ok(owners)
}

pub async fn set_plan(
    State(app): State<Shared>,
    PlatformAdmin(_): PlatformAdmin,
    Path(user): Path<String>,
    body: Json,
) -> Answer {
    let body = body.flat(&PLAN)?;
    let plan = body["plan"].as_str().unwrap_or_default();
    match set_plans(&app, &[check_id(&user)?], plan).await?.first() {
        Some(owned) => answer(200, json!({ "ok": true, "workspaceId": owned["id"], "plan": plan })),
        None => fail(400, NO_WORKSPACE),
    }
}

pub async fn bulk_update(State(app): State<Shared>, PlatformAdmin(me): PlatformAdmin, body: Json) -> Answer {
    let body = body.flat(&BULK)?;
    let ids = body["userIds"].as_array().into_iter().flatten().filter_map(Value::as_str);
    let mut users: Vec<Uuid> = ids.filter_map(|id| id.parse().ok()).collect();
    users.sort_unstable();
    users.dedup();
    let role = body["role"].as_str();
    if role.is_some() && users.contains(&me) {
        return fail(400, "Cannot change your own platform role");
    }
    let mut changed = json!({ "roleUpdated": 0, "planUpdated": 0 });
    if let Some(role) = role {
        changed["roleUpdated"] = set_roles(&app, &users, role).await?.into();
    }
    if let Some(plan) = body["plan"].as_str() {
        changed["planUpdated"] = set_plans(&app, &users, plan).await?.len().into();
    }
    answer(200, json!({ "data": changed }))
}

/// The first workspace the user owns.
async fn find_workspace(app: &Shared, user: Uuid) -> Result<Value, Failure> {
    const QUERY: &str = "
        SELECT w.id, w.plan, w.max_projects_override FROM workspaces w
        JOIN workspace_members m ON m.workspace_id = w.id
        WHERE m.user_id = $1 AND m.role = 'owner' ORDER BY w.created_at LIMIT 1";
    app.db.one(QUERY, params![user]).await?.map_or_else(|| fail(404, NO_WORKSPACE), Ok)
}

async fn balance(app: &Shared, user: Uuid, workspace: &Value) -> Result<Value, Failure> {
    Ok(credits::balance(&app.db, &user.to_string(), workspace["id"].as_str().unwrap_or_default()).await?)
}

pub async fn read_credits(
    State(app): State<Shared>,
    PlatformAdmin(_): PlatformAdmin,
    Path(user): Path<String>,
) -> Answer {
    let user = check_id(&user)?;
    let workspace = find_workspace(&app, user).await?;
    let mut balance = balance(&app, user, &workspace).await?;
    balance["workspaceId"] = workspace["id"].clone();
    answer(200, balance)
}

pub async fn set_credits(
    State(app): State<Shared>,
    PlatformAdmin(_): PlatformAdmin,
    Path(user): Path<String>,
    body: Json,
) -> Answer {
    let body = body.flat(&CREDITS)?;
    let user = check_id(&user)?;
    let workspace = find_workspace(&app, user).await?;
    // Makes the row if there is none.
    balance(&app, user, &workspace).await?;
    const QUERY: &str = "
        UPDATE credit_balances SET
          daily_credits = coalesce($3, daily_credits),
          monthly_credits = coalesce($4, monthly_credits),
          rollover_credits = coalesce($5, rollover_credits),
          daily_credits_used = CASE WHEN $6 THEN 0 ELSE daily_credits_used END,
          monthly_credits_used = CASE WHEN $6 THEN 0 ELSE monthly_credits_used END,
          daily_reset_at = CASE WHEN $6 THEN now() + interval '1 day' ELSE daily_reset_at END,
          monthly_reset_at = CASE WHEN $6
            THEN date_trunc('month', now()) + interval '1 month' ELSE monthly_reset_at END,
          updated_at = now()
        WHERE user_id = $1 AND workspace_id = $2";
    let [daily, monthly, rollover] =
        ["dailyCredits", "monthlyCredits", "rolloverCredits"].map(|name| body[name].as_i64());
    let values = params![user, workspace["id"].as_str(), daily, monthly, rollover, body["resetUsage"] == true];
    app.db.all(QUERY, values).await?;
    answer(200, json!({ "ok": true, "balance": balance(&app, user, &workspace).await? }))
}

pub async fn overrides(
    State(app): State<Shared>,
    PlatformAdmin(_): PlatformAdmin,
    Path(user): Path<String>,
) -> Answer {
    const QUERY: &str = "SELECT * FROM user_feature_overrides WHERE user_id = $1 ORDER BY feature_key";
    answer(200, app.db.all(QUERY, params![check_id(&user)?]).await?.into())
}

pub async fn read_project_limit(
    State(app): State<Shared>,
    PlatformAdmin(_): PlatformAdmin,
    Path(user): Path<String>,
) -> Answer {
    let workspace = find_workspace(&app, check_id(&user)?).await?;
    let usual = limits(workspace["plan"].as_str().unwrap_or_default()).projects;
    let changed = workspace["max_projects_override"].as_i64();
    let limit = json!({
        "workspaceId": workspace["id"],
        "plan": workspace["plan"],
        "planDefault": usual,
        "override": changed,
        "effective": changed.or(usual),
    });
    answer(200, limit)
}

pub async fn set_project_limit(
    State(app): State<Shared>,
    PlatformAdmin(_): PlatformAdmin,
    Path(user): Path<String>,
    body: Json,
) -> Answer {
    let body = body.flat(&PROJECTS)?;
    let workspace = find_workspace(&app, check_id(&user)?).await?;
    let limit = body["maxProjects"].as_i64();
    const QUERY: &str = "UPDATE workspaces SET max_projects_override = $2, updated_at = now() WHERE id = $1";
    app.db.all(QUERY, params![workspace["id"].as_str(), limit]).await?;
    answer(200, json!({ "ok": true, "maxProjects": limit }))
}
