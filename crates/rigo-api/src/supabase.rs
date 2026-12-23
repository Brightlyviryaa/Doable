//! Projects at Supabase, of a user who gave access to their account:
//! <https://supabase.com/docs/reference/api>.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, TimeDelta, Utc};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use tokio::{sync::Mutex, time::Instant};
use uuid::Uuid;

use crate::{
    App,
    http::Failure,
    integrations::{Owner, Way, ask, change, expiry, find, keys, read, renew},
    limits::{PROVISION_INTERVAL, PROVISION_TIMEOUT},
};

/// Access to an account, which gives access to its projects.
pub const ACCOUNT: &str = "supabase-mgmt";

#[derive(Debug)]
pub struct Refused {
    /// The access has ended.
    pub signed_out: bool,
    pub reason: String,
}

impl From<String> for Refused {
    fn from(reason: String) -> Self {
        Self { signed_out: false, reason }
    }
}

async fn call(app: &App, token: &str, method: Method, path: &str, body: Option<Value>) -> Result<Value, Refused> {
    let url = app.integrations.address(&format!("https://api.supabase.com/v1/{path}"));
    let mut request = app.integrations.client.request(method, url).bearer_auth(token);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let (status, body) = ask(request).await?;
    if status.is_success() {
        return Ok(body);
    }
    let reason = body["message"].as_str().or(status.canonical_reason()).unwrap_or_default();
    let reason: String = format!("Supabase answered {}: {reason}", status.as_u16()).chars().take(300).collect();
    Err(Refused { signed_out: status == StatusCode::UNAUTHORIZED, reason })
}

/// Of a project. It becomes part of addresses.
pub fn is_reference(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Runs SQL in a project, and gives the rows of the last query.
pub async fn query(app: &App, token: &str, project: &str, sql: &str) -> Result<Value, Refused> {
    if !is_reference(project) {
        return Err("This is not a project at Supabase".to_owned().into());
    }
    let path = format!("projects/{project}/database/query");
    call(app, token, Method::POST, &path, Some(json!({ "query": sql }))).await
}

/// Those that work.
pub async fn projects(app: &App, token: &str) -> Result<Vec<Value>, Refused> {
    let found = call(app, token, Method::GET, "projects", None).await?;
    let works = |one: &&Value| one["status"] == "ACTIVE_HEALTHY" && one["id"].as_str().is_some_and(is_reference);
    let show = |one: &Value| {
        json!({
            "id": one["id"], "name": one["name"],
            "description": format!("Region: {}", one["region"].as_str().unwrap_or_default()),
            "meta": { "region": one["region"], "organizationId": one["organization_id"], "projectRef": one["id"] },
        })
    };
    Ok(found.as_array().into_iter().flatten().filter(works).map(show).collect())
}

pub async fn organizations(app: &App, token: &str) -> Result<Vec<Value>, Refused> {
    let found = call(app, token, Method::GET, "organizations", None).await?;
    Ok(found.as_array().into_iter().flatten().map(|one| json!({ "id": one["id"], "name": one["name"] })).collect())
}

/// What gives access to a project, as the servers of projects want it.
pub async fn credentials(app: &App, token: &str, project: &str) -> Result<Value, Refused> {
    let found = call(app, token, Method::GET, &format!("projects/{project}/api-keys"), None).await?;
    let key = |name: &str| {
        let mut keys = found.as_array().into_iter().flatten();
        keys.find(|key| key["name"] == name).and_then(|key| key["api_key"].as_str())
    };
    let (service, anon) = (key("service_role"), key("anon"));
    let Some(either) = service.or(anon) else {
        return Err("No API keys found for this project".to_owned().into());
    };
    let mut credentials = json!({ "url": format!("https://{project}.supabase.co"), "apiKey": either });
    for (name, key) in [("anonKey", anon), ("serviceRoleKey", service)] {
        if let Some(key) = key {
            credentials[name] = key.into();
        }
    }
    Ok(credentials)
}

/// Whether what gives access to a project does. It has to answer, too.
pub async fn check(app: &App, credentials: &Value) -> Result<(), Refused> {
    let text = |name: &str| credentials[name].as_str().unwrap_or_default();
    let url = app.integrations.address(&format!("{}/rest/v1/", text("url")));
    let request = app.integrations.client.get(url).header("apikey", text("apiKey")).bearer_auth(text("apiKey"));
    let (status, _) = ask(request).await?;
    if status.is_success() { Ok(()) } else { Err(format!("Supabase API returned {}", status.as_u16()).into()) }
}

/// Makes a project, and returns its id and the password of its database.
pub async fn create(app: &App, token: &str, name: &str, owner: &str, region: &str) -> Result<(String, String), Refused> {
    let mut password = [0; 24];
    getrandom::fill(&mut password).map_err(|error| error.to_string())?;
    let password = URL_SAFE_NO_PAD.encode(password);
    let body = json!({ "name": name, "organization_id": owner, "region": region, "db_pass": password });
    let made = call(app, token, Method::POST, "projects", Some(body)).await?;
    let id = made["id"].as_str().or(made["ref"].as_str()).filter(|id| is_reference(id));
    let id = id.ok_or_else(|| "Supabase did not say which project it made".to_owned())?;
    Ok((id.to_owned(), password))
}

/// Waits until a new project works.
pub async fn wait(app: &App, token: &str, project: &str) -> Result<(), Refused> {
    let end = Instant::now() + PROVISION_TIMEOUT;
    while Instant::now() < end {
        // Until it is there, asking fails.
        let about = call(app, token, Method::GET, &format!("projects/{project}"), None).await;
        if about.is_ok_and(|about| about["status"] == "ACTIVE_HEALTHY") {
            return Ok(());
        }
        tokio::time::sleep(PROVISION_INTERVAL).await;
    }
    Err(format!("Timed out waiting for Supabase project {project}. It may still start: connect it later.").into())
}

/// What a service gave for an account, as it is saved.
pub fn as_saved(tokens: &Value, refresh: Option<&str>) -> Value {
    let mut account = json!({ "access_token": tokens["access_token"] });
    if let Some(refresh) = tokens["refresh_token"].as_str().or(refresh) {
        account["refresh_token"] = refresh.into();
    }
    if let Some(at) = expiry(tokens) {
        account["expires_at"] = at.into();
    }
    account
}

/// One at a time, as what renews access may work only once.
static RENEWING: Mutex<()> = Mutex::const_new(());

fn usable(account: &Value) -> Option<&str> {
    let ends = account["expires_at"].as_str().and_then(|at| DateTime::parse_from_rfc3339(at).ok());
    let soon = ends.is_some_and(|ends| ends < Utc::now() + TimeDelta::minutes(2));
    account["access_token"].as_str().or(account["accessToken"].as_str()).filter(|token| !soon && !token.is_empty())
}

/// Access to the account of a user. Nothing if they have to give it (again).
pub async fn token(app: &App, user: Uuid, workspace: &str) -> Result<Option<String>, Failure> {
    let owner = Owner { user: Some(user), workspace, project: None };
    let Some((_, account)) = read(app, ACCOUNT, &owner).await? else { return Ok(None) };
    if let Some(token) = usable(&account) {
        return Ok(Some(token.to_owned()));
    }
    let _renewing = RENEWING.lock().await;
    // Another request may have done it.
    let Some((id, account)) = read(app, ACCOUNT, &owner).await? else { return Ok(None) };
    if let Some(token) = usable(&account) {
        return Ok(Some(token.to_owned()));
    }
    let Some(refresh) = account["refresh_token"].as_str() else { return Ok(None) };
    let Some((name, login)) = find("supabase").and_then(|one| Way::Account.at(one)) else { return Ok(None) };
    let Some(keys) = keys(app, name, workspace, "").await? else { return Ok(None) };
    let tokens = match renew(app, login, &keys, refresh).await {
        Ok(tokens) => tokens,
        Err(error) => {
            tracing::warn!("cannot renew access to Supabase: {error}");
            return Ok(None);
        }
    };
    change(app, &id, workspace, &as_saved(&tokens, Some(refresh))).await?;
    Ok(tokens["access_token"].as_str().map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_ends_soon_is_not_used() {
        assert_eq!(usable(&json!({ "access_token": "a" })), Some("a"));
        let at = |seconds| as_saved(&json!({ "access_token": "a", "expires_in": seconds }), Some("r"));
        assert_eq!(usable(&at(3600)), Some("a"));
        assert_eq!(usable(&at(60)), None);
        assert_eq!(at(60)["refresh_token"], "r");
        assert!(is_reference("abcDEF-1") && !is_reference("a/b") && !is_reference(""));
    }
}
