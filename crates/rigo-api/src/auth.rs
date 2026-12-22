//! Who someone is: passwords, and the tokens they get for them.

use std::{env::var, time::Duration};

use argon2::{Algorithm, Argon2, Params, PasswordHasher, PasswordVerifier, Version, password_hash::phc::PasswordHash};
use axum::{
    extract::{Request, State},
    middleware::Next,
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::{
    App, Shared,
    http::{Failure, fail},
    limits::MAX_HASHES,
    params,
    rate::{Budget, Limiter, address, is_off},
    social::Social,
    totp,
};

/// For someone who is not known, so that they are refused as slowly as others.
const NOBODY: &str = "$argon2id$v=19$m=65536,t=3,p=4$S4AnMc1RU8Dg5A5c2aa6GQ$CghcPwG8vOeHyewRAObkUOKXU+MZjkGY9mocRlW0Nys";
/// Seconds for typing the code of the app.
const CHALLENGE: i64 = 5 * 60;
const CHALLENGED: &str = "mfa_challenge";

/// How often one address may try what lets someone in.
pub struct Limits {
    pub login: Limiter,
    pub register: Limiter,
    pub forgot: Limiter,
    pub reset: Limiter,
    pub enroll: Limiter,
    pub sensitive: Limiter,
    /// Codes of one account, wherever they come from.
    codes: Limiter,
}

impl Default for Limits {
    fn default() -> Self {
        let quarter = |max| Limiter::new(max, Duration::from_secs(15 * 60));
        let hour = |max| Limiter::new(max, Duration::from_secs(60 * 60));
        Self {
            login: quarter(10),
            register: hour(5),
            forgot: hour(3),
            reset: hour(5),
            enroll: hour(20),
            sensitive: hour(10),
            codes: quarter(10),
        }
    }
}

pub struct Auth {
    /// Seconds that tokens are good for.
    access: i64,
    refresh: i64,
    /// What an app for codes calls us.
    pub issuer: String,
    /// Makes someone the owner of the platform, until then.
    pub install: Option<(String, Option<DateTime<Utc>>)>,
    pub limits: Option<Limits>,
    pub social: Social,
    hashing: Semaphore,
}

/// `15m`, `7 days` or seconds.
fn seconds(text: &str) -> Option<i64> {
    let text = text.trim();
    let end = text.find(|c: char| !c.is_ascii_digit()).unwrap_or(text.len());
    let unit = match text[end..].trim().to_ascii_lowercase().chars().next() {
        None | Some('s') => 1,
        Some('m') => 60,
        Some('h') => 60 * 60,
        Some('d') => 24 * 60 * 60,
        Some('w') => 7 * 24 * 60 * 60,
        Some(_) => return None,
    };
    text[..end].parse::<i64>().ok()?.checked_mul(unit).filter(|seconds| *seconds > 0)
}

impl Auth {
    pub fn new(social: Social, limits: Option<Limits>) -> Self {
        Self {
            access: 15 * 60,
            refresh: 7 * 24 * 60 * 60,
            issuer: "Doable".into(),
            install: None,
            limits,
            social,
            hashing: Semaphore::new(MAX_HASHES),
        }
    }

    pub fn from_env(production: bool) -> Result<Self, String> {
        let text = |name: &str| var(name).ok().filter(|text| !text.is_empty());
        if production && is_off() {
            return Err("RATE_LIMIT_DISABLED would let anyone guess passwords; unset it".into());
        }
        let social = Social::from_env().map_err(|error| error.to_string())?;
        let mut auth = Self::new(social, (!is_off()).then(Limits::default));
        let lifetime = |name: &str, usual| match text(name) {
            Some(given) => seconds(&given).unwrap_or_else(|| {
                tracing::warn!("{name} is not a time such as 15m");
                usual
            }),
            None => usual,
        };
        auth.access = lifetime("JWT_ACCESS_TOKEN_EXPIRES_IN", auth.access);
        auth.refresh = lifetime("JWT_REFRESH_TOKEN_EXPIRES_IN", auth.refresh);
        auth.issuer = text("MFA_ISSUER_NAME").unwrap_or(auth.issuer);
        let until = text("INSTALL_BOOTSTRAP_TOKEN_EXPIRES_AT").and_then(|time| time.parse().ok());
        auth.install = text("INSTALL_BOOTSTRAP_TOKEN").map(|token| (token, until));
        Ok(auth)
    }
}

/// Which limit a route has.
pub type Which = fn(&Limits) -> &Limiter;

pub async fn limit(State((app, which)): State<(Shared, Which)>, request: Request, next: Next) -> Response {
    let Some(limits) = &app.auth.limits else { return next.run(request).await };
    let budget = which(limits).take(address(&request), std::time::Instant::now());
    let mut response = match budget {
        Budget::Spent(_) => too_many::<()>().map_or_else(Failure::into_response, IntoResponse::into_response),
        _ => next.run(request).await,
    };
    budget.headers(response.headers_mut());
    response
}

fn too_many<T>() -> Result<T, Failure> {
    fail(429, "Too many requests, please try again later.")
}

/// Hashing takes 64 MB, so only a few passwords at a time are looked at.
async fn hashing<T: Send + 'static>(app: &App, work: impl FnOnce() -> T + Send + 'static) -> Result<T, Failure> {
    let turn = app.auth.hashing.acquire().await?;
    let result = tokio::task::spawn_blocking(work).await?;
    drop(turn);
    Ok(result)
}

pub async fn hash(app: &App, password: &str) -> Result<String, Failure> {
    let password = password.to_owned();
    let hash = hashing(app, move || {
        let params = Params::new(64 * 1024, 3, 4, None).map_err(|error| error.to_string())?;
        let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
        argon.hash_password(password.as_bytes()).map(|hash| hash.to_string()).map_err(|error| error.to_string())
    });
    Ok(hash.await??)
}

/// Whether it is their password. `None` is someone without one, or nobody.
pub async fn is_password(app: &App, hash: Option<&str>, password: &str) -> Result<bool, Failure> {
    let known = hash.is_some();
    let (hash, password) = (hash.unwrap_or(NOBODY).to_owned(), password.to_owned());
    let right = hashing(app, move || {
        let hash = PasswordHash::new(&hash).map_err(|error| error.to_string())?;
        Ok::<_, String>(Argon2::default().verify_password(password.as_bytes(), &hash).is_ok())
    });
    Ok(right.await?? && known)
}

macro_rules! users {
    ($rest:literal) => {
        concat!(
            "SELECT id, email, password_hash, display_name, avatar_url, is_platform_admin, platform_role,
               approval_status, created_at, updated_at,
               EXISTS (SELECT FROM user_mfa_factors WHERE user_id = users.id AND verified_at IS NOT NULL) AS has_mfa
             FROM users WHERE ", $rest
        )
    };
}

pub async fn find(app: &App, user: Uuid) -> Result<Option<Value>, Failure> {
    Ok(app.db.one(users!("id = $1"), params![user]).await?)
}

pub async fn find_by_email(app: &App, email: &str) -> Result<Option<Value>, Failure> {
    Ok(app.db.one(users!("email = $1"), params![email.to_lowercase()]).await?)
}

/// What the website learns about someone.
pub fn present(user: &Value) -> Value {
    json!({
        "id": user["id"], "email": user["email"], "displayName": user["display_name"], "avatarUrl": user["avatar_url"],
        "isPlatformAdmin": user["is_platform_admin"], "platformRole": user["platform_role"],
        "createdAt": user["created_at"], "updatedAt": user["updated_at"],
    })
}

fn claims(value: Value) -> Map<String, Value> {
    if let Value::Object(claims) = value { claims } else { Map::new() }
}

struct Pair {
    access: String,
    refresh: String,
}

fn sign(app: &App, user: &Value) -> Result<Pair, Failure> {
    Ok(Pair {
        access: app.tokens.sign(claims(json!({ "sub": user["id"], "email": user["email"] })), app.auth.access)?,
        // Two of the same second would otherwise be the same.
        refresh: app.tokens.sign(claims(json!({ "sub": user["id"], "jti": Uuid::new_v4().to_string() })), app.auth.refresh)?,
    })
}

fn present_pair(app: &App, pair: &Pair) -> Value {
    json!({ "accessToken": pair.access, "refreshToken": pair.refresh, "expiresIn": app.auth.access })
}

/// Signs someone in. What expired of them is forgotten.
pub async fn issue(app: &App, user: &Value) -> Result<Value, Failure> {
    let pair = sign(app, user)?;
    const QUERY: &str = "
        WITH old AS (DELETE FROM refresh_tokens WHERE user_id = $1 AND expires_at < now())
        INSERT INTO refresh_tokens (user_id, token_hash, expires_at)
        VALUES ($1, $2, now() + $3::int8 * interval '1 second')";
    let user = user["id"].as_str();
    app.db.all(QUERY, params![user, totp::hash(&pair.refresh), app.auth.refresh]).await?;
    Ok(present_pair(app, &pair))
}

/// Gives a new pair for a refresh token, which works once. `None` when it does
/// not work, or its owner may not sign in any more.
pub async fn renew(app: &App, refresh: &str) -> Result<Option<(Value, Value)>, Failure> {
    let Some(claims) = app.tokens.open(refresh, None) else { return Ok(None) };
    let Some(user) = claims["sub"].as_str().and_then(|id| id.parse().ok()) else { return Ok(None) };
    let Some(user) = find(app, user).await?.filter(|user| user["approval_status"] == "approved") else {
        return Ok(None);
    };
    let pair = sign(app, &user)?;
    const QUERY: &str = "
        WITH old AS (DELETE FROM refresh_tokens WHERE token_hash = $1 AND user_id = $2 AND expires_at > now() RETURNING user_id)
        INSERT INTO refresh_tokens (user_id, token_hash, expires_at)
        SELECT user_id, $3, now() + $4::int8 * interval '1 second' FROM old RETURNING id";
    let values = params![totp::hash(refresh), user["id"].as_str(), totp::hash(&pair.refresh), app.auth.refresh];
    let renewed = app.db.one(QUERY, values).await?;
    Ok(renewed.map(|_| (present_pair(app, &pair), user)))
}

/// Instead of the tokens, for someone who also needs a code.
pub fn challenge(app: &App, user: &Value) -> Result<String, Failure> {
    let claims = claims(json!({ "sub": user["id"], "email": user["email"], "purpose": CHALLENGED }));
    Ok(app.tokens.sign(claims, CHALLENGE)?)
}

pub fn challenged(app: &App, token: &str) -> Option<Uuid> {
    app.tokens.open(token, Some(CHALLENGED))?["sub"].as_str()?.parse().ok()
}

/// Uses a code of someone's app, or one of those to keep. Says whether it was one
/// of those.
pub async fn use_code(app: &App, user: Uuid, given: &str) -> Result<bool, Failure> {
    let limits = app.auth.limits.as_ref();
    let budget = limits.map(|limits| limits.codes.take(user.to_string(), std::time::Instant::now()));
    if matches!(budget, Some(Budget::Spent(_))) {
        return too_many();
    }
    const FACTOR: &str = "SELECT id, secret_ciphertext FROM user_mfa_factors WHERE user_id = $1 AND verified_at IS NOT NULL";
    let Some(factor) = app.db.one(FACTOR, params![user]).await? else { return fail(401, "MFA is not enabled") };
    if let Some(hash) = totp::recovery_hash(given) {
        const USE: &str = "
            WITH code AS (
              UPDATE mfa_recovery_codes SET used_at = now() WHERE user_id = $1 AND code_hash = $2 AND used_at IS NULL
              RETURNING user_id
            )
            UPDATE user_mfa_factors factor SET last_used_at = now() FROM code
            WHERE factor.user_id = code.user_id AND verified_at IS NOT NULL RETURNING factor.id";
        return match app.db.one(USE, params![user, hash]).await? {
            Some(_) => Ok(true),
            None => fail(401, "Invalid recovery code"),
        };
    }
    let Ok(secret) = app.vault.unseal(factor["secret_ciphertext"].as_str().unwrap_or_default()) else {
        return fail(401, "MFA secret could not be decrypted");
    };
    // Someone who sees a code being typed cannot use it again.
    const USE: &str = "
        UPDATE user_mfa_factors SET last_used_at = greatest(now(), to_timestamp($2::float8))
        WHERE id = $1 AND (last_used_at IS NULL OR extract(epoch FROM last_used_at) < $2) RETURNING id";
    let step = totp::step_of(&secret, given.trim(), Utc::now().timestamp());
    if let Some(step) = step {
        let start = (step * totp::STEP) as f64;
        if app.db.one(USE, params![factor["id"].as_str(), start]).await?.is_some() {
            return Ok(false);
        }
    }
    fail(401, "Invalid code")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifetimes() {
        for (text, right) in [("15m", 900), ("900", 900), (" 4 hours ", 14_400), ("7d", 604_800), ("30s", 30)] {
            assert_eq!(seconds(text), Some(right), "{text}");
        }
        for text in ["", "m", "0", "5x", "-1", "99999999999999999d"] {
            assert_eq!(seconds(text), None, "{text}");
        }
    }

    #[test]
    fn nobody_has_a_hash_like_others() {
        let hash = PasswordHash::new(NOBODY).unwrap();
        assert_eq!(hash.params.to_string(), "m=65536,t=3,p=4");
    }
}
