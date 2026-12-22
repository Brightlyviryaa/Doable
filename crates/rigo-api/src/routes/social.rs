//! Signing in with GitHub or Google, and connecting an account of GitHub: for
//! Copilot, or for repositories.
//!
//! Each starts with a signed `state` that the service gives back. Signing in also
//! leaves its number in a cookie, so nobody can be signed in, by a link, to the
//! account of someone else. Repositories are only connected to whoever asked, by
//! the website, which is signed in.

use std::{collections::HashMap, sync::LazyLock};

use axum::{
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::IntoResponse,
};
use serde_json::{Value, json};
use uuid::Uuid;

use super::signups::{config, is_blocked};
use crate::{
    Shared,
    audit::Client,
    auth::{challenge, find, issue},
    http::{Answer, Failure, Json, User, data, fail},
    newcomers, params,
    social::{Person, encode, github_address, github_person, google_address, google_person},
    zod::{Schema, object, text, without_tags},
};

type Given = Query<HashMap<String, String>>;

const STATE: &str = "social";
const COOKIE: &str = "doable_social";
/// Seconds for signing in at the service.
const STATE_LIFE: i64 = 10 * 60;
/// Reading who someone is, and their addresses.
const LOGIN: &str = "read:user user:email";
const REPOSITORIES: &str = "repo read:user";

static CONNECT: LazyLock<Schema> = LazyLock::new(|| object([("returnTo", text())]));
static FINISH: LazyLock<Schema> =
    LazyLock::new(|| object([("code", text().min(1).max(2000)), ("state", text().min(1).max(4000))]));

/// A page of the website: a path without a host.
fn page(path: Option<&str>) -> Option<&str> {
    path.filter(|path| {
        path.starts_with('/')
            && !path.starts_with("//")
            && path.len() <= 512
            && !path.contains(|c: char| c == '\\' || c.is_control())
    })
}

fn go(url: &str) -> Answer {
    Ok((StatusCode::FOUND, [(header::LOCATION, url)]).into_response())
}

/// Goes to a service, and leaves the number of the state in a cookie.
fn leave(app: &Shared, url: &str, nonce: &str) -> Answer {
    let mut response = go(url)?;
    let secure = if app.auth.social.returns.login.starts_with("https:") { "; Secure" } else { "" };
    let cookie = format!("{COOKIE}={nonce}; Path=/; Max-Age={STATE_LIFE}; HttpOnly; SameSite=Lax{secure}");
    response.headers_mut().insert(header::SET_COOKIE, HeaderValue::from_str(&cookie)?);
    Ok(response)
}

/// Signs a state, and gives its number too.
fn state(app: &Shared, kind: &str, user: &str, more: &Value) -> Result<(String, String), Failure> {
    let nonce = Uuid::new_v4().simple().to_string();
    let state = json!({ "sub": user, "purpose": STATE, "kind": kind, "nonce": nonce, "more": more });
    let Value::Object(claims) = state else { return Err("not claims".into()) };
    Ok((app.tokens.sign(claims, STATE_LIFE)?, nonce))
}

fn open(app: &Shared, kind: &str, state: Option<&String>) -> Option<Value> {
    app.tokens.open(state?, Some(STATE)).filter(|state| state["kind"] == kind)
}

/// The state, if it was this browser that left.
fn returned(app: &Shared, kind: &str, state: Option<&String>, headers: &HeaderMap) -> Option<Value> {
    let state = open(app, kind, state)?;
    let cookies = headers.get_all(header::COOKIE).iter().filter_map(|cookies| cookies.to_str().ok());
    let mut cookies = cookies.flat_map(|cookies| cookies.split(';')).filter_map(|cookie| cookie.trim().split_once('='));
    cookies.any(|(name, value)| name == COOKIE && state["nonce"] == value).then_some(state)
}

pub async fn github(State(app): State<Shared>, Query(query): Given) -> Answer {
    let more = json!({ "returnTo": page(query.get("returnTo").map(String::as_str)) });
    let (state, nonce) = state(&app, "github", "-", &more)?;
    let url = github_address(&app, &app.auth.social.returns.login, LOGIN, &state).await;
    match url {
        Ok(url) => leave(&app, &url, &nonce),
        Err(_) => go(&format!("{}/login?error=oauth_failed", app.mail.site)),
    }
}

pub async fn google(State(app): State<Shared>, Query(query): Given) -> Answer {
    let more = json!({ "returnTo": page(query.get("returnTo").map(String::as_str)) });
    let (state, nonce) = state(&app, "google", "-", &more)?;
    match google_address(&app, &state).await {
        Ok(url) => leave(&app, &url, &nonce),
        Err(_) => go(&format!("{}/login?error=oauth_failed", app.mail.site)),
    }
}

pub async fn copilot(State(app): State<Shared>, Query(query): Given) -> Answer {
    let is = |name: &str, value: &str| query.get(name).is_some_and(|given| given == value);
    let workspace = query.get("workspaceId").filter(|id| id.parse::<Uuid>().is_ok());
    let more = json!({
        "workspaceId": workspace, "scope": if is("scope", "workspace") { "workspace" } else { "user" },
        "fromWizard": is("fromWizard", "1"),
    });
    let (state, nonce) = state(&app, "copilot", "-", &more)?;
    match github_address(&app, &app.auth.social.returns.copilot, LOGIN, &state).await {
        Ok(url) => leave(&app, &url, &nonce),
        Err(_) => go(&format!("{}/ai-settings?error=oauth_failed", app.mail.site)),
    }
}

/// What went wrong, for the log.
fn log(failure: Failure, what: &str) {
    if let Failure::Internal(error) = failure {
        tracing::warn!("{what}: {error}");
    }
}

pub async fn from_github(
    State(app): State<Shared>,
    Query(query): Given,
    headers: HeaderMap,
    client: Client,
) -> Answer {
    let login = format!("{}/login", app.mail.site);
    let Some(code) = query.get("code") else { return go(&format!("{login}?error=missing_code")) };
    let Some(state) = returned(&app, "github", query.get("state"), &headers) else {
        return go(&format!("{login}?error=invalid_state"));
    };
    let result = async {
        let person = github_person(&app, code, &app.auth.social.returns.login).await?;
        enter(&app, "github", &person, page(state["more"]["returnTo"].as_str()), &client).await
    };
    result.await.or_else(|failure| {
        log(failure, "signing in with GitHub");
        go(&format!("{login}?error=oauth_failed"))
    })
}

pub async fn from_google(
    State(app): State<Shared>,
    Query(query): Given,
    headers: HeaderMap,
    client: Client,
) -> Answer {
    let login = format!("{}/login", app.mail.site);
    let Some(code) = query.get("code") else { return go(&format!("{login}?error=missing_code")) };
    let Some(state) = returned(&app, "google", query.get("state"), &headers) else {
        return go(&format!("{login}?error=invalid_state"));
    };
    let result = async {
        let person = google_person(&app, code).await?;
        enter(&app, "google", &person, page(state["more"]["returnTo"].as_str()), &client).await
    };
    result.await.or_else(|failure| {
        log(failure, "signing in with Google");
        go(&format!("{login}?error=oauth_failed"))
    })
}

/// Finds the account of someone, first by who they are at the service, then by
/// their address, which the service checked. Whoever has none gets one.
async fn account(app: &Shared, service: &str, person: &Person, email: &str) -> Result<Value, Failure> {
    const KNOWN: &str = "
        WITH known AS (
          SELECT id FROM users WHERE CASE $1 WHEN 'github' THEN github_id ELSE google_id END = $2 OR email = $3
          ORDER BY (CASE $1 WHEN 'github' THEN github_id ELSE google_id END = $2) IS TRUE DESC LIMIT 1
        )
        UPDATE users SET github_id = CASE $1 WHEN 'github' THEN coalesce(github_id, $2) ELSE github_id END,
          google_id = CASE $1 WHEN 'google' THEN coalesce(google_id, $2) ELSE google_id END,
          display_name = coalesce(display_name, $4), avatar_url = coalesce(avatar_url, $5)
        FROM known WHERE users.id = known.id RETURNING users.id";
    const NEW: &str = "
        INSERT INTO users (email, display_name, avatar_url, github_id, google_id, approval_status)
        VALUES ($3, $4, $5, CASE $1 WHEN 'github' THEN $2 END, CASE $1 WHEN 'google' THEN $2 END, $6)
        ON CONFLICT DO NOTHING RETURNING id";
    let name = Some(without_tags(&person.name)).filter(|name| !name.is_empty());
    let known = params![service, person.id.as_str(), email, name.as_deref(), person.avatar.as_deref()];
    let mut found = app.db.one(KNOWN, known).await?;
    if found.is_none() {
        let status = if config(app).await?["enabled"] == true { "pending" } else { "approved" };
        let new = params![service, person.id.as_str(), email, name.as_deref(), person.avatar.as_deref(), status];
        found = app.db.one(NEW, new).await?;
    }
    if found.is_none() {
        // Another request was faster.
        let known = params![service, person.id.as_str(), email, name.as_deref(), person.avatar.as_deref()];
        found = app.db.one(KNOWN, known).await?;
    }
    let id = found.unwrap_or_default()["id"].as_str().unwrap_or_default().parse()?;
    Ok(find(app, id).await?.ok_or("the account is gone")?)
}

/// Signs someone in, and goes to the website, with the tokens where servers do not
/// see them.
async fn enter(
    app: &Shared,
    service: &str,
    person: &Person,
    return_to: Option<&str>,
    client: &Client,
) -> Answer {
    let site = &app.mail.site;
    let refused = |message: &str| {
        go(&format!("{site}/login?{}", encode(&[("error", "ACCOUNT_DENIED"), ("message", message)])))
    };
    let Some(email) = person.email.as_deref().map(str::to_lowercase) else {
        return go(&format!("{site}/login?error=no_email"));
    };
    if is_blocked(app, &email).await? {
        return refused("This email address cannot be registered.");
    }
    let user = account(app, service, person, &email).await?;
    match user["approval_status"].as_str() {
        Some("approved") => {}
        Some("pending") => {
            let config = config(app).await?;
            let message = config["pending_message"].as_str().unwrap_or_default();
            return go(&format!("{site}/login?{}", encode(&[("pending", "1"), ("message", message)])));
        }
        _ => return refused("Your signup was not approved."),
    }
    newcomers::welcome(app, &user, false, None, client).await;
    let mut values = Vec::new();
    let (token, tokens);
    if user["has_mfa"] == true {
        token = challenge(app, &user)?;
        values.push(("mfaToken", token.as_str()));
    } else {
        tokens = issue(app, &user).await?;
        for name in ["accessToken", "refreshToken"] {
            values.push((name, tokens[name].as_str().unwrap_or_default()));
        }
    }
    values.extend(return_to.map(|path| ("returnTo", path)));
    go(&format!("{site}/auth/callback#{}", encode(&values)))
}

/// Gives the token of GitHub to the page that saves it as an account for Copilot.
pub async fn from_copilot(State(app): State<Shared>, Query(query): Given, headers: HeaderMap) -> Answer {
    let settings = format!("{}/ai-settings", app.mail.site);
    let Some(code) = query.get("code") else { return go(&format!("{settings}?error=missing_code")) };
    let Some(state) = returned(&app, "copilot", query.get("state"), &headers) else {
        return go(&format!("{settings}?error=invalid_state"));
    };
    let person = match github_person(&app, code, &app.auth.social.returns.copilot).await {
        Ok(person) => person,
        Err(failure) => {
            log(failure, "connecting Copilot");
            return go(&format!("{settings}?error=oauth_failed"));
        }
    };
    let more = &state["more"];
    let mut values = vec![
        ("githubToken", person.token.as_str()), ("githubLogin", &person.login), ("githubId", &person.id),
        ("scope", more["scope"].as_str().unwrap_or("user")),
    ];
    if more["fromWizard"] == true {
        values.push(("fromWizard", "1"));
    }
    values.extend(more["workspaceId"].as_str().map(|id| ("workspaceId", id)));
    go(&format!("{settings}/callback#{}", encode(&values)))
}

/// Where to go for connecting repositories.
pub async fn connect(State(app): State<Shared>, User(user): User, body: Json) -> Answer {
    let body = body.fields(&CONNECT)?;
    let Some(path) = page(body["returnTo"].as_str()) else { return fail(400, "returnTo must be a path") };
    let (state, _) = state(&app, "repositories", &user.to_string(), &json!({ "returnTo": path }))?;
    match github_address(&app, &app.auth.social.returns.repository, REPOSITORIES, &state).await {
        Ok(url) => data(json!({ "url": url })),
        Err(failure) => {
            log(failure, "connecting GitHub");
            fail(503, "GitHub is not set up on this server")
        }
    }
}

/// Goes to the page that finishes it: only the website knows who is signed in.
pub async fn from_connecting(State(app): State<Shared>, Query(query): Given) -> Answer {
    let site = &app.mail.site;
    let Some(code) = query.get("code") else { return go(&format!("{site}?error=github_missing_code")) };
    let state = query.get("state").filter(|state| open(&app, "repositories", Some(state)).is_some());
    let Some(state) = state else { return go(&format!("{site}?error=github_invalid_state")) };
    go(&format!("{site}/connect/github#{}", encode(&[("code", code), ("state", state)])))
}

pub async fn finish(State(app): State<Shared>, User(user): User, body: Json) -> Answer {
    let body = body.fields(&FINISH)?;
    let state = body["state"].as_str().map(str::to_owned);
    let state = open(&app, "repositories", state.as_ref()).filter(|state| state["sub"] == user.to_string());
    let Some(state) = state else { return fail(400, "This was started by someone else, or too long ago") };
    let code = body["code"].as_str().unwrap_or_default();
    let person = match github_person(&app, code, &app.auth.social.returns.repository).await {
        Ok(person) => person,
        Err(failure) => {
            log(failure, "connecting GitHub");
            return fail(502, "GitHub did not accept it. Try again.");
        }
    };
    const QUERY: &str = "
        INSERT INTO github_user_tokens (user_id, github_username, github_id, access_token_encrypted, scopes)
        VALUES ($1, $2, $3, pgp_sym_encrypt($4, $5), $6)
        ON CONFLICT (user_id) DO UPDATE SET github_username = excluded.github_username,
          github_id = excluded.github_id, access_token_encrypted = excluded.access_token_encrypted,
          scopes = excluded.scopes, updated_at = now()";
    let values = params![
        user, person.login.as_str(), person.id.as_str(), person.token.as_str(), &app.ai.passphrase, "repo,read:user",
    ];
    app.db.all(QUERY, values).await?;
    data(json!({ "returnTo": state["more"]["returnTo"], "githubUsername": person.login }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_pages_of_the_website() {
        assert_eq!(page(Some("/editor/1?x=2")), Some("/editor/1?x=2"));
        for path in ["", "x", "//evil.example", "/\\evil.example", "https://evil.example", "/a\nb"] {
            assert_eq!(page(Some(path)), None, "{path}");
        }
    }
}
