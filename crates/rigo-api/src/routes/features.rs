//! Which features are on, and for whom. All but asking for oneself is for admins
//! of the platform.

use std::{collections::HashMap, sync::LazyLock};

use axum::extract::{Path, Query, State};
use serde_json::{Value, json};
use uuid::Uuid;

use super::admin_users::ROLES;
use crate::{
    Shared,
    db::is_duplicate,
    http::{Answer, Json, PlatformAdmin, User, answer, fail, refuse},
    params,
    plans::PLANS,
    zod::{Bool, Rule, Schema, object, one_of, text, uuid},
};

type One = Path<String>;

static UPDATE: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("enabled", Bool.optional()),
        ("minPlan", one_of(PLANS).nullish()),
        ("minRole", one_of(ROLES).nullish()),
        ("label", text().min(1).optional()),
        ("description", text().nullish()),
    ])
});
static CREATE: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("featureKey", text().min(1).rule(Rule::Pattern(is_key, "Invalid"))),
        ("label", text().min(1)),
        ("description", text().optional()),
        ("enabled", Bool.optional()),
        ("minPlan", one_of(PLANS).nullish()),
        ("minRole", one_of(ROLES).nullish()),
    ])
});
static OVERRIDE: LazyLock<Schema> = LazyLock::new(|| object([("userId", uuid()), ("enabled", Bool)]));
static DNS: LazyLock<Schema> = LazyLock::new(|| object([("mode", one_of(&["per_publish", "wildcard"]))]));

/// The code asks for these, so they can be turned off but not deleted.
const BUILT_IN: [&str; 10] = [
    "ai_chat", "analytics", "billing", "publish", "integrations", "mcp", "templates", "marketplace", "community",
    "skills",
];

const MISSING: &str = "Feature not found";

fn is_key(key: &str) -> bool {
    !key.is_empty() && key.bytes().all(|c| c.is_ascii_lowercase() || c == b'_')
}

/// Whether the first is below the second, in a list from low to high.
fn below(order: &[&str], given: &str, needed: &str) -> bool {
    let level = |name| order.iter().position(|other| *other == name);
    level(given) < level(needed)
}

fn verdict(found: &Value, role: Option<&str>, plan: Option<&str>) -> (bool, &'static str) {
    match found["own"].as_bool() {
        Some(true) => return (true, "user_override_granted"),
        Some(false) => return (false, "user_override_denied"),
        None => {}
    }
    match found["enabled"].as_bool() {
        None => return (false, "feature_not_found"),
        Some(false) => return (false, "feature_disabled"),
        Some(true) => {}
    }
    if let Some(needed) = found["min_role"].as_str() {
        match role {
            None => return (false, "role_required"),
            Some(role) if below(ROLES, role, needed) => return (false, "insufficient_role"),
            Some(_) => {}
        }
    }
    match (found["min_plan"].as_str(), plan) {
        (Some(needed), Some(plan)) if below(PLANS, plan, needed) => (false, "insufficient_plan"),
        _ => (true, "allowed"),
    }
}

/// Anyone may ask this about themselves.
pub async fn check(
    State(app): State<Shared>,
    User(user): User,
    Path(key): One,
    Query(asked): Query<HashMap<String, String>>,
) -> Answer {
    const QUERY: &str = "
        SELECT u.is_platform_admin AS admin, o.enabled AS own, f.enabled, f.min_plan, f.min_role,
          m.role, w.plan
        FROM (SELECT $1::uuid AS id) me
        LEFT JOIN users u ON u.id = me.id
        LEFT JOIN user_feature_overrides o ON o.user_id = me.id AND o.feature_key = $2
        LEFT JOIN feature_flags f ON f.feature_key = $2
        LEFT JOIN workspaces w ON w.id = $3
        LEFT JOIN workspace_members m ON m.workspace_id = w.id AND m.user_id = me.id";
    let asked = asked.get("workspaceId").filter(|id| !id.is_empty());
    let workspace = asked.and_then(|id| id.parse::<Uuid>().ok());
    let found = app.db.one(QUERY, params![user, &key, workspace]).await?.unwrap_or_default();
    let (allowed, reason) = if found["admin"] == true {
        (true, "platform_admin")
    } else {
        // Without a workspace, plans do not matter.
        let plan = asked.map(|_| found["plan"].as_str().unwrap_or("free"));
        verdict(&found, found["role"].as_str(), plan)
    };
    answer(200, json!({ "allowed": allowed, "reason": reason }))
}

pub async fn list(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    answer(200, app.db.all("SELECT * FROM feature_flags ORDER BY label", &[]).await?.into())
}

pub async fn read(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, Path(key): One) -> Answer {
    match app.db.one("SELECT * FROM feature_flags WHERE feature_key = $1", params![&key]).await? {
        Some(flag) => answer(200, flag),
        None => fail(404, MISSING),
    }
}

pub async fn update(
    State(app): State<Shared>,
    PlatformAdmin(_): PlatformAdmin,
    Path(key): One,
    body: Json,
) -> Answer {
    let body = body.flat(&UPDATE)?;
    // `null` clears these, and what is not there stays.
    const QUERY: &str = "
        UPDATE feature_flags SET enabled = coalesce($2, enabled), label = coalesce($3, label),
          min_plan = CASE WHEN $4 THEN $5 ELSE min_plan END,
          min_role = CASE WHEN $6 THEN $7 ELSE min_role END,
          description = CASE WHEN $8 THEN $9 ELSE description END, updated_at = now()
        WHERE feature_key = $1 RETURNING *";
    let given = |name: &str| body.get(name).is_some();
    let words = |name: &str| body[name].as_str();
    let values = params![
        &key, body["enabled"].as_bool(), words("label"),
        given("minPlan"), words("minPlan"), given("minRole"), words("minRole"),
        given("description"), words("description"),
    ];
    match app.db.one(QUERY, values).await? {
        Some(flag) => answer(200, flag),
        None => fail(404, MISSING),
    }
}

pub async fn create(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, body: Json) -> Answer {
    let body = body.flat(&CREATE)?;
    const QUERY: &str = "
        INSERT INTO feature_flags (feature_key, label, description, enabled, min_plan, min_role)
        VALUES ($1, $2, $3, $4, $5, $6) RETURNING *";
    let words = |name: &str| body[name].as_str();
    let enabled = body["enabled"].as_bool().unwrap_or(true);
    let values = params![
        words("featureKey"), words("label"), words("description"), enabled, words("minPlan"), words("minRole"),
    ];
    match app.db.one(QUERY, values).await {
        Err(error) if is_duplicate(&error) => fail(409, "Feature key already exists"),
        flag => answer(201, flag?.unwrap_or_default()),
    }
}

pub async fn remove(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, Path(key): One) -> Answer {
    if BUILT_IN.contains(&key.as_str()) {
        return refuse(403, json!({
            "error": "System feature flags cannot be deleted",
            "hint": "Use PATCH /admin/features/:key { enabled: false } to disable.",
        }));
    }
    const QUERY: &str = "DELETE FROM feature_flags WHERE feature_key = $1 RETURNING feature_key";
    match app.db.one(QUERY, params![&key]).await? {
        Some(_) => answer(200, json!({ "ok": true })),
        None => fail(404, MISSING),
    }
}

pub async fn list_overrides(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, Path(key): One) -> Answer {
    const QUERY: &str = "
        SELECT o.*, u.email, u.display_name FROM user_feature_overrides o JOIN users u ON u.id = o.user_id
        WHERE o.feature_key = $1 ORDER BY u.email";
    answer(200, app.db.all(QUERY, params![&key]).await?.into())
}

pub async fn set_override(
    State(app): State<Shared>,
    PlatformAdmin(_): PlatformAdmin,
    Path(key): One,
    body: Json,
) -> Answer {
    let body = body.flat(&OVERRIDE)?;
    const QUERY: &str = "
        INSERT INTO user_feature_overrides (user_id, feature_key, enabled)
        SELECT u.id, f.feature_key, $3 FROM users u, feature_flags f WHERE u.id = $1 AND f.feature_key = $2
        ON CONFLICT (user_id, feature_key) DO UPDATE SET enabled = excluded.enabled
        RETURNING user_id";
    match app.db.one(QUERY, params![body["userId"].as_str(), &key, body["enabled"].as_bool()]).await? {
        Some(_) => answer(200, json!({ "ok": true })),
        None => fail(404, "User or feature not found"),
    }
}

pub async fn remove_override(
    State(app): State<Shared>,
    PlatformAdmin(_): PlatformAdmin,
    Path((key, user)): Path<(String, String)>,
) -> Answer {
    const QUERY: &str = "
        DELETE FROM user_feature_overrides WHERE user_id = $1 AND feature_key = $2 RETURNING user_id";
    let user = user.parse::<Uuid>().ok();
    match app.db.one(QUERY, params![user, &key]).await? {
        Some(_) => answer(200, json!({ "ok": true })),
        None => fail(404, "Override not found"),
    }
}

/// Whether each published site gets a DNS record, or one covers them all.
pub async fn dns_mode(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    let row = app.db.one("SELECT value FROM platform_settings WHERE key = 'dns_mode'", &[]).await?;
    let wildcard = row.as_ref().is_some_and(|row| row["value"] == "wildcard");
    let mode = if wildcard { "wildcard" } else { "per_publish" };
    answer(200, json!({ "mode": mode, "defaulted": row.is_none() }))
}

pub async fn set_dns_mode(State(app): State<Shared>, PlatformAdmin(me): PlatformAdmin, body: Json) -> Answer {
    let body = body.flat(&DNS)?;
    const QUERY: &str = "
        INSERT INTO platform_settings (key, value, updated_by) VALUES ('dns_mode', $1, $2)
        ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = now(),
          updated_by = excluded.updated_by";
    app.db.all(QUERY, params![body["mode"].as_str(), me]).await?;
    answer(200, json!({ "mode": body["mode"] }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn features_need_a_role_and_a_plan() {
        let flag = json!({ "enabled": true, "min_role": "admin", "min_plan": "pro" });
        for (role, plan, allowed) in [
            (None, None, (false, "role_required")),
            (Some("member"), Some("pro"), (false, "insufficient_role")),
            (Some("owner"), Some("free"), (false, "insufficient_plan")),
            (Some("admin"), Some("business"), (true, "allowed")),
        ] {
            assert_eq!(verdict(&flag, role, plan), allowed, "{role:?} {plan:?}");
        }
        assert_eq!(verdict(&json!({}), None, None), (false, "feature_not_found"));
        assert_eq!(verdict(&json!({ "own": true }), None, None), (true, "user_override_granted"));
    }
}
