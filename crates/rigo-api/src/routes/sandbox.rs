//! Which tools and hosts projects of a workspace may use, and what was run.

use std::{collections::HashMap, sync::LazyLock};

use axum::extract::{Path, Query, State};
use serde_json::json;
use uuid::Uuid;

use super::{check_admin, check_member, usage::date, whole_number};
use crate::{
    Shared,
    db::{is_duplicate, iso},
    http::{Answer, Json, User, answer, data, fail},
    params,
    zod::{Schema, object, one_of, text},
};

type One = Path<String>;
type Two = Path<(String, String)>;

fn action() -> Schema {
    one_of(&["allow", "deny"])
}

fn priority() -> Schema {
    Schema::Number { whole: true, min: Some(0.0), max: Some(10_000.0) }.optional()
}

static SETTINGS: LazyLock<Schema> = LazyLock::new(|| {
    object([("tool_default_action", action().optional()), ("network_default_action", action().optional())])
});
static ADD: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("rule_type", one_of(&["tool", "network"])),
        ("pattern", text().min(1).max(500)),
        ("action", action()),
        ("priority", priority()),
        ("description", text().max(500).nullish()),
    ])
});
static UPDATE: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("pattern", text().min(1).max(500).optional()),
        ("action", action().optional()),
        ("priority", priority()),
        ("description", text().max(500).nullish()),
    ])
});

const TWICE: &str = "A rule with this type, pattern, and action already exists in this workspace";
const MISSING: &str = "Rule not found";

pub async fn settings(State(app): State<Shared>, User(user): User, Path(workspace): One) -> Answer {
    check_member(&app, &workspace, user).await?;
    const QUERY: &str = "
        SELECT tool_default_action, network_default_action FROM workspace_sandbox_settings WHERE workspace_id = $1";
    let none = || json!({ "tool_default_action": "allow", "network_default_action": "allow" });
    data(app.db.one(QUERY, params![&workspace]).await?.unwrap_or_else(none))
}

pub async fn update_settings(
    State(app): State<Shared>,
    User(user): User,
    Path(workspace): One,
    body: Json,
) -> Answer {
    let body = body.validated(&SETTINGS)?;
    check_admin(&app, &workspace, user).await?;
    const QUERY: &str = "
        INSERT INTO workspace_sandbox_settings AS old
          (workspace_id, tool_default_action, network_default_action, updated_by)
        VALUES ($1, coalesce($2::sandbox_rule_action, 'allow'), coalesce($3::sandbox_rule_action, 'allow'), $4)
        ON CONFLICT (workspace_id) DO UPDATE SET
          tool_default_action = coalesce($2::sandbox_rule_action, old.tool_default_action),
          network_default_action = coalesce($3::sandbox_rule_action, old.network_default_action),
          updated_by = $4
        RETURNING *";
    let [tool, network] = ["tool_default_action", "network_default_action"].map(|name| body[name].as_str());
    data(app.db.one(QUERY, params![&workspace, tool, network, user]).await?.unwrap_or_default())
}

pub async fn rules(State(app): State<Shared>, User(user): User, Path(workspace): One) -> Answer {
    check_member(&app, &workspace, user).await?;
    const QUERY: &str = "
        SELECT id, workspace_id, rule_type, pattern, action, priority, description
        FROM workspace_sandbox_rules WHERE workspace_id = $1 ORDER BY rule_type, priority, created_at";
    data(app.db.all(QUERY, params![&workspace]).await?)
}

pub async fn add_rule(State(app): State<Shared>, User(user): User, Path(workspace): One, body: Json) -> Answer {
    let body = body.validated(&ADD)?;
    check_admin(&app, &workspace, user).await?;
    const QUERY: &str = "
        INSERT INTO workspace_sandbox_rules
          (workspace_id, rule_type, pattern, action, priority, description, created_by)
        VALUES ($1, $2, $3, $4, coalesce($5, 100), $6, $7)
        RETURNING id, workspace_id, rule_type, pattern, action, priority, description";
    let values = params![
        &workspace,
        body["rule_type"].as_str(),
        body["pattern"].as_str(),
        body["action"].as_str(),
        body["priority"].as_i64(),
        body["description"].as_str(),
        user,
    ];
    match app.db.one(QUERY, values).await {
        Err(error) if is_duplicate(&error) => fail(409, TWICE),
        rule => answer(201, json!({ "data": rule? })),
    }
}

pub async fn update_rule(
    State(app): State<Shared>,
    User(user): User,
    Path((workspace, rule)): Two,
    body: Json,
) -> Answer {
    let body = body.validated(&UPDATE)?;
    check_admin(&app, &workspace, user).await?;
    let Ok(rule) = rule.parse::<Uuid>() else { return fail(404, MISSING) };
    const QUERY: &str = "
        UPDATE workspace_sandbox_rules SET
          pattern = coalesce($3, pattern),
          action = coalesce($4, action),
          priority = coalesce($5, priority),
          description = coalesce($6, description)
        WHERE id = $1 AND workspace_id = $2
        RETURNING id, workspace_id, rule_type, pattern, action, priority, description";
    let values = params![
        rule,
        &workspace,
        body["pattern"].as_str(),
        body["action"].as_str(),
        body["priority"].as_i64(),
        body["description"].as_str(),
    ];
    match app.db.one(QUERY, values).await {
        Err(error) if is_duplicate(&error) => fail(409, TWICE),
        rule => rule?.map_or_else(|| fail(404, MISSING), data),
    }
}

pub async fn remove_rule(State(app): State<Shared>, User(user): User, Path((workspace, rule)): Two) -> Answer {
    check_admin(&app, &workspace, user).await?;
    let Ok(rule) = rule.parse::<Uuid>() else { return fail(404, MISSING) };
    const QUERY: &str = "DELETE FROM workspace_sandbox_rules WHERE id = $1 AND workspace_id = $2 RETURNING id";
    match app.db.one(QUERY, params![rule, &workspace]).await? {
        Some(rule) => data(json!({ "id": rule["id"], "deleted": true })),
        None => fail(404, MISSING),
    }
}

pub async fn audit(
    State(app): State<Shared>,
    User(user): User,
    Path(workspace): One,
    Query(asked): Query<HashMap<String, String>>,
) -> Answer {
    if check_member(&app, &workspace, user).await.is_err() {
        return fail(403, "Not a member");
    }
    let since = match asked.get("since").filter(|since| !since.is_empty()) {
        None => None,
        Some(since) => match date(since) {
            None => return fail(400, "Invalid date"),
            since => since.map(iso),
        },
    };
    let limit = match asked.get("limit").and_then(|limit| whole_number(limit)) {
        None | Some(0) => 100,
        Some(limit) => limit.clamp(1, 500),
    };
    const QUERY: &str = "
        SELECT * FROM audit_sandbox_spawn
        WHERE workspace_id = $1 AND ($2::timestamptz IS NULL OR started_at >= $2)
        ORDER BY started_at DESC LIMIT $3";
    answer(200, json!({ "audit": app.db.all(QUERY, params![&workspace, since, limit]).await? }))
}

/// What a program of a kind may do in projects of a workspace. Node runs them.
pub async fn profile(State(app): State<Shared>, User(user): User, Path((workspace, key)): Two) -> Answer {
    check_member(&app, &workspace, user).await?;
    let body = json!({ "workspace": workspace, "user": user.to_string(), "profile": key });
    let profile = app.gateway.ask("/internal/sandbox", &app.internal_secret, &body).await;
    answer(200, json!({ "profile": profile.unwrap_or_else(|why| json!({ "error": why })) }))
}

/// Which ways there are on this server to keep programs apart.
pub async fn backends(State(app): State<Shared>, User(user): User, Path(workspace): One) -> Answer {
    check_admin(&app, &workspace, user).await?;
    let found = app.gateway.ask("/internal/sandbox", &app.internal_secret, &json!({})).await?;
    answer(200, json!({ "backends": found }))
}
