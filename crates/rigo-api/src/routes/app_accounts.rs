//! Accounts that people have in the apps of users, such as the customers of a
//! shop. They have nothing to do with those of this platform.

use std::time::Instant;

use axum::{
    extract::State,
    http::{HeaderMap, HeaderValue, header},
    response::IntoResponse,
};
use serde_json::{Map, Value, json};
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use super::community::execute;
use crate::{
    Shared,
    apps::Caller,
    audit::Client,
    auth::{hash, is_password},
    http::{Answer, Failure, Json, answer, refuse},
    params,
    rate::Budget,
};

const COOKIE: &str = "doable_app_session";
const SECONDS: i64 = 30 * 24 * 60 * 60;

fn deny<T>(status: u16, code: &str, why: Option<&str>) -> Result<T, Failure> {
    let mut body = json!({ "ok": false, "error": code });
    if let Some(why) = why {
        body["message"] = why.into();
    }
    refuse(status, body)
}

/// Something before an `@`, and a name with a dot in it after.
fn is_email(text: &str) -> bool {
    let Some((name, host)) = text.split_once('@') else { return false };
    let dotted = host.char_indices().any(|(at, letter)| letter == '.' && at > 0 && at + 1 < host.len());
    !name.is_empty() && dotted && !host.contains('@') && !text.contains(char::is_whitespace) && text.len() <= 320
}

fn text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// The answer to someone who is signed in now. The app may keep the token, but
/// only the cookie lasts longer than the page, which is in a frame.
fn welcome(app: &Shared, project: Uuid, person: &Value) -> Answer {
    let mut claims = Map::new();
    claims.insert("sub".into(), person["id"].clone());
    claims.insert("projectId".into(), project.to_string().into());
    claims.insert("email".into(), person["email"].clone());
    if person["name"].is_string() {
        claims.insert("name".into(), person["name"].clone());
    }
    claims.insert("adm".into(), person["isAdmin"].clone());
    claims.insert("kind".into(), "app-session".into());
    // So that it is no key to this platform.
    claims.insert("purpose".into(), "app-session".into());
    let token = app.tokens.sign(claims, SECONDS).map_err(|error| error.to_string())?;
    let cookie = format!("{COOKIE}={token}; Path=/; Max-Age={SECONDS}; HttpOnly; Secure; SameSite=None");
    let answer = answer(200, json!({ "ok": true, "token": token, "user": person }))?;
    Ok(([(header::SET_COOKIE, cookie)], answer).into_response())
}

pub async fn sign_up(State(app): State<Shared>, caller: Caller, body: Json) -> Answer {
    caller.count(&app)?;
    let body = body.or_empty().value()?;
    let email = text(&body["email"]).trim().to_lowercase();
    let password = text(&body["password"]);
    let name = (!body["name"].is_null()).then(|| text(&body["name"]).chars().take(200).collect::<String>());
    if !is_email(&email) {
        return deny(400, "INVALID_EMAIL", None);
    }
    if password.encode_utf16().count() < 8 {
        return deny(400, "WEAK_PASSWORD", Some("Password must be at least 8 characters."));
    }
    let taken = || deny(409, "EMAIL_TAKEN", Some("An account with this email already exists."));
    const KNOWN: &str = "SELECT id FROM app_end_users WHERE project_id = $1 AND email = $2";
    if app.db.one(KNOWN, params![caller.project, &email]).await?.is_some() {
        return taken();
    }
    let hash = hash(&app, &password).await?;

    // Whoever is the first owns the app. Of two at once, only one is.
    let mut client = app.db.pool().get().await?;
    let work = client.transaction().await?;
    execute(&work, "SELECT FROM projects WHERE id = $1 FOR UPDATE", params![caller.project]).await?;
    const ADD: &str = "
        INSERT INTO app_end_users (id, project_id, email, name, password_hash, is_admin)
        VALUES ($1, $2, $3, $4, $5, NOT EXISTS (SELECT FROM app_end_users WHERE project_id = $2))";
    let id = Uuid::new_v4();
    match execute(&work, ADD, params![id, caller.project, &email, name, hash]).await {
        Err(error) if error.code() == Some(&SqlState::UNIQUE_VIOLATION) => return taken(),
        added => added?,
    };
    work.commit().await?;
    drop(client);
    const ADDED: &str = "SELECT id, email, name, is_admin AS \"isAdmin\" FROM app_end_users WHERE id = $1";
    let person = app.db.one(ADDED, params![id]).await?.unwrap_or_default();
    welcome(&app, caller.project, &person)
}

pub async fn sign_in(State(app): State<Shared>, caller: Caller, client: Client, body: Json) -> Answer {
    caller.count(&app)?;
    let body = body.or_empty().value()?;
    let email = text(&body["email"]).trim().to_lowercase();
    let password = text(&body["password"]);
    if email.is_empty() || password.is_empty() {
        return deny(400, "INVALID_CREDENTIALS", None);
    }
    if let Some(limits) = &app.auth.limits {
        let from = client.address.unwrap_or_default();
        let who: String = email.chars().take(320).collect();
        if let Budget::Spent(_) = limits.login.take(format!("{} {who} {from}", caller.project), Instant::now()) {
            return deny(429, "RATE_LIMITED", Some("Too many attempts. Try again later."));
        }
    }
    const QUERY: &str = "
        SELECT id, email, name, is_admin AS \"isAdmin\", password_hash FROM app_end_users
        WHERE project_id = $1 AND email = $2";
    let mut person = app.db.one(QUERY, params![caller.project, &email]).await?.unwrap_or_default();
    let hash = person.as_object_mut().and_then(|person| person.remove("password_hash"));
    if !is_password(&app, hash.as_ref().and_then(Value::as_str), &password).await? {
        return deny(401, "INVALID_CREDENTIALS", Some("Incorrect email or password."));
    }
    welcome(&app, caller.project, &person)
}

/// Who is signed in to the app of a project: the claims of their token.
pub(super) fn session(app: &Shared, project: Uuid, headers: &HeaderMap) -> Option<Value> {
    let given = |name: &str| headers.get(name).and_then(|value| value.to_str().ok()).filter(|text| !text.is_empty());
    let cookie = || {
        let pairs = given("cookie")?.split(';').filter_map(|pair| pair.trim().split_once('='));
        pairs.filter(|(name, _)| *name == COOKIE).map(|(_, value)| value).next()
    };
    let claims = app.tokens.read(given("x-doable-app-session").map(str::trim).or_else(cookie)?)?;
    let here = claims["kind"] == "app-session" && claims["projectId"] == project.to_string();
    (here && claims["sub"].as_str().is_some_and(|id| !id.is_empty())).then_some(claims)
}

pub async fn me(State(app): State<Shared>, caller: Caller, headers: HeaderMap) -> Answer {
    let user = session(&app, caller.project, &headers).map(|claims| {
        json!({
            "id": claims["sub"], "email": claims["email"], "name": claims["name"], "isAdmin": claims["adm"] == true,
        })
    });
    answer(200, json!({ "ok": true, "user": user }))
}

pub async fn sign_out() -> Answer {
    let cookie = HeaderValue::from_static("doable_app_session=; Path=/; Max-Age=0; HttpOnly; Secure; SameSite=None");
    let answer = answer(200, json!({ "ok": true }))?;
    Ok(([(header::SET_COOKIE, cookie)], answer).into_response())
}

#[cfg(test)]
mod tests {
    use super::is_email;

    #[test]
    fn what_looks_like_an_address() {
        for good in ["a@b.c", "a.b+c@x.example.com", "a@.b.c"] {
            assert!(is_email(good), "{good}");
        }
        for bad in ["", "x", "@b.c", "a@b", "a@.c", "a@c.", "a b@c.d", "a@b@c.d"] {
            assert!(!is_email(bad), "{bad}");
        }
    }
}
