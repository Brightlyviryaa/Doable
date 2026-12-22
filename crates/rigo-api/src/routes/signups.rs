//! For admins of the platform: who may sign up.

use std::sync::LazyLock;

use axum::extract::{Path, State};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    Shared,
    db::json,
    http::{Answer, Failure, Json, PlatformAdmin, answer, fail, refuse},
    newcomers, params,
    zod::{Bool, Schema, flatten, object, text, trim},
};

static CONFIG: LazyLock<Schema> =
    LazyLock::new(|| object([("enabled", Bool), ("pending_message", text().max(2000).optional())]));
static BLOCK: LazyLock<Schema> = LazyLock::new(|| object([("reason", text().max(500).optional())]));

const PENDING: &str = "Doable is invite-only right now. You have successfully signed up to be on the list and you \
    will receive your surprise to enjoy it very soon.";
const MISSING: &str = "User not found";

fn check_id(user: &str) -> Result<Uuid, Failure> {
    user.parse().or_else(|_| fail(404, MISSING))
}

pub async fn config(app: &Shared) -> Result<Value, Failure> {
    let row = app.db.one("SELECT value FROM platform_config WHERE key = 'signup_approval'", &[]).await?;
    let mut value = row.unwrap_or_default()["value"].clone();
    // Older versions saved JSON in a JSON string.
    if let Some(inner) = value.as_str().and_then(|text| serde_json::from_str(text).ok()) {
        value = inner;
    }
    let message = value["pending_message"].as_str().filter(|text| !trim(text).is_empty()).unwrap_or(PENDING);
    Ok(json!({ "enabled": value["enabled"] == true, "pending_message": message }))
}

pub async fn read_config(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    answer(200, config(&app).await?)
}

pub async fn set_config(State(app): State<Shared>, PlatformAdmin(me): PlatformAdmin, body: Json) -> Answer {
    let body = body.value().unwrap_or_else(|_| json!({}));
    let body = CONFIG.parse(&body).or_else(|issues| {
        refuse(400, json!({ "error": "Validation failed", "details": flatten(&issues) }))
    })?;
    let message = body["pending_message"].as_str().map(trim).filter(|text| !text.is_empty()).unwrap_or(PENDING);
    let config = json!({ "enabled": body["enabled"], "pending_message": message });
    const QUERY: &str = "
        INSERT INTO platform_config (key, value, updated_at, updated_by) VALUES ('signup_approval', $1, now(), $2)
        ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = now(), updated_by = excluded.updated_by";
    app.db.all(QUERY, params![json(&config), me]).await?;
    answer(200, config)
}

pub async fn list(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    macro_rules! people {
        ($rest:literal) => {
            concat!(
                "SELECT id, email, display_name, avatar_url, approval_status, password_hash IS NOT NULL AS has_password,
                   github_id IS NOT NULL AS has_github, google_id IS NOT NULL AS has_google, created_at
                 FROM users WHERE approval_status = ", $rest
            )
        };
    }
    let pending = app.db.all(people!("'pending' ORDER BY created_at DESC"), &[]).await?;
    let decided = app.db.all(people!("'rejected' ORDER BY updated_at DESC LIMIT 20"), &[]).await?;
    answer(200, json!({ "pending": pending, "recentlyDecided": decided, "config": config(&app).await? }))
}

/// Whether an address may never sign up.
pub async fn is_blocked(app: &Shared, email: &str) -> Result<bool, Failure> {
    const QUERY: &str = "SELECT email FROM blocked_signup_emails WHERE email = $1";
    Ok(app.db.one(QUERY, params![email.to_lowercase()]).await?.is_some())
}

pub async fn approve(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, Path(user): Path<String>) -> Answer {
    const QUERY: &str = "
        UPDATE users SET approval_status = 'approved' WHERE id = $1 RETURNING id, email, display_name";
    let Some(user) = app.db.one(QUERY, params![check_id(&user)?]).await? else { return fail(404, MISSING) };
    // They had no use for a workspace until now. If it fails, they get one when
    // they sign in.
    if let Err(Failure::Internal(error)) = newcomers::ensure_workspace(&app, &user).await {
        tracing::error!("someone was approved, but has no workspace: {error}");
    }
    answer(200, json!({ "ok": true, "user_id": user["id"], "approval_status": "approved" }))
}

pub async fn deny(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, Path(user): Path<String>) -> Answer {
    const QUERY: &str = "UPDATE users SET approval_status = 'rejected' WHERE id = $1 RETURNING id";
    match app.db.one(QUERY, params![check_id(&user)?]).await? {
        Some(user) => answer(200, json!({ "ok": true, "user_id": user["id"], "approval_status": "rejected" })),
        None => fail(404, MISSING),
    }
}

pub async fn block(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    Path(user): Path<String>,
    body: Json,
) -> Answer {
    let user = check_id(&user)?;
    // A reason that makes no sense does not stop it.
    let body = body.value().ok().and_then(|body| BLOCK.parse(&body).ok()).unwrap_or_default();
    let Some(found) = app.db.one("SELECT email FROM users WHERE id = $1", params![user]).await? else {
        return fail(404, MISSING);
    };
    let email = found["email"].as_str().unwrap_or_default();
    const QUERY: &str = "
        WITH denied AS (UPDATE users SET approval_status = 'rejected' WHERE id = $1)
        INSERT INTO blocked_signup_emails (email, reason, blocked_by) VALUES ($2, $3, $4)
        ON CONFLICT (email) DO UPDATE SET reason = excluded.reason, blocked_by = excluded.blocked_by,
          blocked_at = now()";
    app.db.all(QUERY, params![user, email.to_lowercase(), body["reason"].as_str(), me]).await?;
    answer(200, json!({ "ok": true, "user_id": user.to_string(), "email": email, "blocked": true }))
}

pub async fn list_blocked(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    const QUERY: &str = "
        SELECT email, reason, blocked_at, blocked_by FROM blocked_signup_emails ORDER BY blocked_at DESC";
    answer(200, json!({ "blocked": app.db.all(QUERY, &[]).await? }))
}

pub async fn unblock(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, Path(email): Path<String>) -> Answer {
    const QUERY: &str = "DELETE FROM blocked_signup_emails WHERE email = $1 RETURNING email";
    let removed = app.db.one(QUERY, params![email.to_lowercase()]).await?.is_some();
    answer(200, json!({ "ok": removed }))
}
