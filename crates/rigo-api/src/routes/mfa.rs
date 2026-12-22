//! The second step of signing in, for those who want one: a code of an app.

use std::sync::LazyLock;

use axum::extract::State;
use chrono::Utc;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    Shared,
    auth::{challenged, find, is_password, issue, present, use_code},
    db::array,
    http::{Answer, Failure, Json, User, answer, fail},
    params, totp,
    zod::{Schema, object, text},
};

static FINISH: LazyLock<Schema> = LazyLock::new(|| object([("code", text().min(6).max(6))]));
static VERIFY: LazyLock<Schema> =
    LazyLock::new(|| object([("mfaToken", text().min(10)), ("code", text().min(6).max(32))]));
static SURE: LazyLock<Schema> =
    LazyLock::new(|| object([("password", text().min(1)), ("code", text().min(6).max(32))]));

async fn unused(app: &Shared, user: Uuid) -> Result<Value, Failure> {
    const QUERY: &str = "SELECT count(*)::int4 AS count FROM mfa_recovery_codes WHERE user_id = $1 AND used_at IS NULL";
    Ok(app.db.one(QUERY, params![user]).await?.unwrap_or_default()["count"].take())
}

pub async fn status(State(app): State<Shared>, User(user): User) -> Answer {
    const QUERY: &str = "
        SELECT label, verified_at, last_used_at FROM user_mfa_factors WHERE user_id = $1 AND verified_at IS NOT NULL";
    let Some(factor) = app.db.one(QUERY, params![user]).await? else {
        return answer(200, json!({ "enabled": false }));
    };
    answer(200, json!({
        "enabled": true, "label": factor["label"], "verifiedAt": factor["verified_at"],
        "lastUsedAt": factor["last_used_at"], "unusedRecoveryCodes": unused(&app, user).await?,
    }))
}

pub async fn start(State(app): State<Shared>, User(user): User) -> Answer {
    let Some(person) = find(&app, user).await? else { return fail(401, "User not found") };
    // Otherwise whoever finds a computer where someone is signed in could replace
    // it.
    if person["has_mfa"] == true {
        return fail(409, "MFA is already enabled. Disable it first.");
    }
    let secret = totp::new_secret()?;
    const QUERY: &str = "
        WITH old AS (DELETE FROM user_mfa_factors WHERE user_id = $1 AND verified_at IS NULL)
        INSERT INTO user_mfa_factors (user_id, type, secret_ciphertext) VALUES ($1, 'totp', $2)";
    app.db.all(QUERY, params![user, app.vault.seal(&secret)?]).await?;
    let (issuer, account) = (&app.auth.issuer, person["email"].as_str().unwrap_or_default());
    let address = totp::address(issuer, account, &secret);
    answer(200, json!({ "secret": secret, "otpauthUrl": address, "issuer": issuer, "accountName": account }))
}

pub async fn finish(State(app): State<Shared>, User(user): User, body: Json) -> Answer {
    let body = body.or_empty().fields(&FINISH)?;
    const PENDING: &str = "
        SELECT id, secret_ciphertext FROM user_mfa_factors WHERE user_id = $1 AND verified_at IS NULL
        ORDER BY created_at DESC LIMIT 1";
    let Some(pending) = app.db.one(PENDING, params![user]).await? else {
        return fail(400, "No pending enrollment. Start enrollment first.");
    };
    let secret = app.vault.unseal(pending["secret_ciphertext"].as_str().unwrap_or_default());
    let Ok(secret) = secret else { return fail(500, "Failed to read pending secret") };
    let code = body["code"].as_str().unwrap_or_default();
    if totp::step_of(&secret, code, Utc::now().timestamp()).is_none() {
        return fail(400, "Invalid code. Try again.");
    }
    const QUERY: &str = "
        UPDATE user_mfa_factors factor SET verified_at = now() WHERE id = $1 AND verified_at IS NULL AND NOT EXISTS (
          SELECT FROM user_mfa_factors other WHERE other.user_id = factor.user_id AND other.verified_at IS NOT NULL)
        RETURNING label";
    let Some(factor) = app.db.one(QUERY, params![pending["id"].as_str()]).await? else {
        return fail(409, "MFA is already enabled. Disable it first.");
    };
    let codes = replace_codes(&app, user).await?;
    answer(200, json!({ "enabled": true, "recoveryCodes": codes, "label": factor["label"] }))
}

async fn replace_codes(app: &Shared, user: Uuid) -> Result<Vec<String>, Failure> {
    let codes = totp::new_recovery_codes()?;
    let hashes: Vec<_> = codes.iter().filter_map(|code| totp::recovery_hash(code)).collect();
    const QUERY: &str = "
        WITH old AS (DELETE FROM mfa_recovery_codes WHERE user_id = $1)
        INSERT INTO mfa_recovery_codes (user_id, code_hash) SELECT $1, unnest($2::text[])";
    app.db.all(QUERY, params![user, array(&hashes)]).await?;
    Ok(codes)
}

/// Gives the tokens to someone who had the right password, and now a right code.
pub async fn verify(State(app): State<Shared>, body: Json) -> Answer {
    let body = body.or_empty().fields(&VERIFY)?;
    let Some(user) = challenged(&app, body["mfaToken"].as_str().unwrap_or_default()) else {
        return fail(401, "MFA session expired. Please sign in again.");
    };
    let kept = use_code(&app, user, body["code"].as_str().unwrap_or_default()).await?;
    let person = find(&app, user).await?.filter(|user| user["approval_status"] == "approved");
    let Some(person) = person else { return fail(401, "User not found") };
    answer(200, json!({
        "user": present(&person), "tokens": issue(&app, &person).await?, "usedRecovery": kept,
        "unusedRecoveryCodes": unused(&app, user).await?,
    }))
}

/// Asks for the password and a code once more.
async fn check(app: &Shared, user: Uuid, body: Json, missing: &str) -> Result<(), Failure> {
    let body = body.or_empty().fields(&SURE)?;
    let person = find(app, user).await?.unwrap_or_default();
    let Some(hash) = person["password_hash"].as_str() else { return fail(401, missing) };
    if !is_password(app, Some(hash), body["password"].as_str().unwrap_or_default()).await? {
        return fail(401, "Invalid password");
    }
    use_code(app, user, body["code"].as_str().unwrap_or_default()).await.map(|_| ())
}

pub async fn disable(State(app): State<Shared>, User(user): User, body: Json) -> Answer {
    check(&app, user, body, "Password verification required to disable MFA").await?;
    // They have to sign in again wherever they are.
    const QUERY: &str = "
        WITH factors AS (DELETE FROM user_mfa_factors WHERE user_id = $1),
        codes AS (DELETE FROM mfa_recovery_codes WHERE user_id = $1)
        DELETE FROM refresh_tokens WHERE user_id = $1";
    app.db.all(QUERY, params![user]).await?;
    answer(200, json!({ "enabled": false }))
}

pub async fn renew_codes(State(app): State<Shared>, User(user): User, body: Json) -> Answer {
    check(&app, user, body, "Password verification required").await?;
    answer(200, json!({ "recoveryCodes": replace_codes(&app, user).await? }))
}
