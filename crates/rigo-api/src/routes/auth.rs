//! Signing up, signing in and passwords.

use std::{collections::HashMap, sync::LazyLock};

use axum::extract::{Query, State};
use serde_json::{Value, json};

use super::signups::{config, is_blocked};
use crate::{
    Shared,
    audit::Client,
    auth::{challenge, find, find_by_email, hash, is_password, issue, present, renew},
    http::{Answer, Failure, Json, User, answer, fail, refuse},
    mail, newcomers, params, totp,
    zod::{self, Rule, Schema, object, text, without_tags},
};

const EMAIL: Rule = Rule::Pattern(zod::is_email, "Invalid email address");

static REGISTER: LazyLock<Schema> = LazyLock::new(|| {
    let least = Rule::Min(8, Some("Password must be at least 8 characters"));
    let strong = Rule::Pattern(is_strong, "Must contain uppercase, lowercase, and a number");
    object([
        ("email", text().rule(EMAIL)),
        ("password", text().rule(least).max(128).rule(strong)),
        ("displayName", text().min(1).max(100).optional()),
    ])
});
static LOGIN: LazyLock<Schema> = LazyLock::new(|| {
    let password = text().rule(Rule::Min(1, Some("Password is required")));
    object([("email", text().rule(EMAIL)), ("password", password)])
});
static RESET: LazyLock<Schema> = LazyLock::new(|| {
    let token = text().rule(Rule::Min(1, Some("Reset token is required")));
    object([("token", token), ("password", text().min(8).max(128))])
});

const BAD_TOKEN: &str = "Invalid or expired reset token";
const TAKEN: &str = "An account with this email already exists";

fn is_strong(text: &str) -> bool {
    let has = |is: fn(&u8) -> bool| text.as_bytes().iter().any(is);
    has(u8::is_ascii_lowercase) && has(u8::is_ascii_uppercase) && has(u8::is_ascii_digit)
}

/// What to call someone in a letter.
fn name_of(user: &Value) -> &str {
    let email = user["email"].as_str().unwrap_or_default();
    user["display_name"].as_str().unwrap_or_else(|| email.split('@').next().unwrap_or("there"))
}

pub async fn register(
    State(app): State<Shared>,
    Query(query): Query<HashMap<String, String>>,
    client: Client,
    body: Json,
) -> Answer {
    let given = body.value()?;
    let body = REGISTER.parse(&given).or_else(|issues| {
        refuse(400, json!({ "error": "Validation failed", "details": zod::by_field(&issues) }))
    })?;
    let name = body["displayName"].as_str().map(without_tags);
    if name.as_deref() == Some("") {
        let details = json!({ "displayName": ["Display name must contain visible text"] });
        return refuse(400, json!({ "error": "Validation failed", "details": details }));
    }
    let email = body["email"].as_str().unwrap_or_default().to_lowercase();
    if find_by_email(&app, &email).await?.is_some() {
        return fail(409, TAKEN);
    }
    if is_blocked(&app, &email).await? {
        return fail(403, "This email address cannot be registered.");
    }
    let config = config(&app).await?;
    let waits = config["enabled"] == true;
    let password = hash(&app, body["password"].as_str().unwrap_or_default()).await?;
    const QUERY: &str = "
        INSERT INTO users (email, password_hash, display_name, approval_status) VALUES ($1, $2, $3, $4)
        ON CONFLICT DO NOTHING RETURNING id, email, display_name";
    let status = if waits { "pending" } else { "approved" };
    let Some(user) = app.db.one(QUERY, params![&email, password, name.as_deref(), status]).await? else {
        return fail(409, TAKEN);
    };
    if waits {
        return answer(201, json!({ "pending": true, "message": config["pending_message"] }));
    }
    let token = given["bootstrap_token"].as_str().or_else(|| query.get("bootstrap").map(String::as_str));
    newcomers::welcome(&app, &user, true, token, &client).await;
    if let Err(Failure::Internal(error)) = mail::welcome(&app, &email, name_of(&user)).await {
        tracing::error!("someone new gets no letter: {error}");
    }
    let id = user["id"].as_str().unwrap_or_default().parse()?;
    // They may run the platform by now.
    let user = find(&app, id).await?.unwrap_or(user);
    let tokens = issue(&app, &user).await?;
    answer(201, json!({ "user": present(&user), "tokens": tokens }))
}

pub async fn login(State(app): State<Shared>, body: Json) -> Answer {
    let body = body.fields(&LOGIN)?;
    let user = find_by_email(&app, body["email"].as_str().unwrap_or_default()).await?.unwrap_or_default();
    if !is_password(&app, user["password_hash"].as_str(), body["password"].as_str().unwrap_or_default()).await? {
        return fail(401, "Invalid email or password");
    }
    match user["approval_status"].as_str() {
        Some("approved") => {}
        Some("pending") => {
            let message = &config(&app).await?["pending_message"];
            return refuse(403, json!({ "error": "PENDING_APPROVAL", "message": message }));
        }
        _ => return refuse(403, json!({ "error": "ACCOUNT_DENIED", "message": "Your signup was not approved." })),
    }
    if user["has_mfa"] == true {
        return answer(200, json!({ "mfaRequired": true, "mfaToken": challenge(&app, &user)?, "expiresIn": 300 }));
    }
    answer(200, json!({ "user": present(&user), "tokens": issue(&app, &user).await? }))
}

pub async fn refresh(State(app): State<Shared>, body: Json) -> Answer {
    let body = body.value()?;
    let Some(token) = body["refreshToken"].as_str().filter(|token| !token.is_empty()) else {
        return fail(400, "Refresh token is required");
    };
    match renew(&app, token).await? {
        Some((tokens, user)) => answer(200, json!({ "user": present(&user), "tokens": tokens })),
        None => fail(401, "Invalid or expired refresh token"),
    }
}

/// Anyone may sign out, also with a token that expired.
pub async fn logout(State(app): State<Shared>, body: Json) -> Answer {
    if let Some(token) = body.value().unwrap_or_default()["refreshToken"].as_str() {
        app.db.all("DELETE FROM refresh_tokens WHERE token_hash = $1", params![totp::hash(token)]).await?;
    }
    answer(200, json!({ "message": "Logged out successfully" }))
}

pub async fn me(State(app): State<Shared>, User(user): User) -> Answer {
    let Some(user) = find(&app, user).await? else { return fail(401, "User not found") };
    if let Err(Failure::Internal(error)) = newcomers::ensure_workspace(&app, &user).await {
        tracing::error!("someone has no workspace: {error}");
    }
    answer(200, json!({ "user": present(&user) }))
}

pub async fn rename(State(app): State<Shared>, User(user): User, body: Json) -> Answer {
    let body = body.value().unwrap_or_default();
    let Some(name) = body["displayName"].as_str() else { return fail(400, "displayName must be a string") };
    let name = without_tags(name);
    if name.is_empty() {
        return fail(400, "Display name must contain visible text");
    }
    if name.encode_utf16().count() > 80 {
        return fail(400, "Display name must be 80 characters or less");
    }
    app.db.all("UPDATE users SET display_name = $2 WHERE id = $1", params![user, name]).await?;
    match find(&app, user).await? {
        Some(user) => answer(200, json!({ "user": present(&user) })),
        None => fail(404, "User not found"),
    }
}

/// Sends a letter with a link. The answer does not tell who has an account.
pub async fn forgot(State(app): State<Shared>, body: Json) -> Answer {
    let body = body.value()?;
    let Some(email) = body["email"].as_str().filter(|email| !email.is_empty()) else {
        return fail(400, "Email is required");
    };
    let result = async {
        let mut token = [0; 32];
        getrandom::fill(&mut token)?;
        let token = hex::encode(token);
        const QUERY: &str = "
            WITH person AS (SELECT id, email, display_name FROM users WHERE email = $1),
            old AS (DELETE FROM password_reset_tokens token USING person WHERE user_id = person.id AND expires_at < now()),
            added AS (
              INSERT INTO password_reset_tokens (user_id, token_hash, expires_at)
              SELECT id, $2, now() + interval '1 hour' FROM person
            )
            SELECT email, display_name FROM person";
        match app.db.one(QUERY, params![email.to_lowercase(), totp::hash(&token)]).await? {
            Some(user) => mail::reset(&app, user["email"].as_str().unwrap_or_default(), name_of(&user), &token).await,
            None => Ok(()),
        }
    };
    if let Err(Failure::Internal(error)) = result.await {
        tracing::error!("someone gets no letter for a new password: {error}");
    }
    answer(200, json!({ "message": "If an account with that email exists, a reset link has been sent." }))
}

pub async fn reset(State(app): State<Shared>, body: Json) -> Answer {
    let body = body.fields(&RESET)?;
    let token = totp::hash(body["token"].as_str().unwrap_or_default());
    const CHECK: &str = "
        SELECT id FROM password_reset_tokens WHERE token_hash = $1 AND used_at IS NULL AND expires_at > now()";
    if app.db.one(CHECK, params![&token]).await?.is_none() {
        return fail(400, BAD_TOKEN);
    }
    let password = hash(&app, body["password"].as_str().unwrap_or_default()).await?;
    // Whoever is signed in with the old password no longer is, and no other link
    // works.
    const QUERY: &str = "
        WITH used AS (
          UPDATE password_reset_tokens SET used_at = now()
          WHERE token_hash = $1 AND used_at IS NULL AND expires_at > now() RETURNING id, user_id
        ), others AS (
          DELETE FROM password_reset_tokens token USING used WHERE token.user_id = used.user_id AND token.id <> used.id
        ), sessions AS (
          DELETE FROM refresh_tokens token USING used WHERE token.user_id = used.user_id
        )
        UPDATE users SET password_hash = $2 FROM used WHERE users.id = used.user_id RETURNING users.id";
    match app.db.one(QUERY, params![&token, password]).await? {
        Some(_) => answer(200, json!({ "message": "Password has been reset successfully" })),
        None => fail(400, BAD_TOKEN),
    }
}
