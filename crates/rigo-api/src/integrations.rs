//! Services that users connect, such as Slack or Supabase, and what gives
//! access to them.
//!
//! The list is in `services/api/registry.json`, next to the packages that it
//! names. What they do is in [`crate::actions`].

use std::{collections::HashMap, env::var, sync::LazyLock};

use aws_lc_rs::{
    digest::{SHA256, digest},
    hmac::{HMAC_SHA256, Key, sign},
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use chrono::Utc;
use reqwest::{Client, RequestBuilder, StatusCode, redirect::Policy};
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::{
    App,
    http::Failure,
    limits::{CONSENT_LIFE, MAX_SERVICE_ANSWER, REACH_TIMEOUT, SERVICE_TIMEOUT},
    params,
};

static ALL: LazyLock<Map<String, Value>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../services/api/registry.json")).expect("a list")
});

pub fn all() -> impl Iterator<Item = &'static Value> {
    ALL.values()
}

pub fn find(id: &str) -> Option<&'static Value> {
    ALL.get(id)
}

fn has(value: &Value, wanted: &str) -> bool {
    value.as_str().is_some_and(|text| text.to_lowercase().contains(wanted))
}

/// Whether what someone searches for, in lower case, is about it.
pub fn matches(one: &Value, wanted: &str) -> bool {
    let tags = one["tags"].as_array().into_iter().flatten();
    [&one["displayName"], &one["description"]].into_iter().chain(tags).any(|text| has(text, wanted))
}

/// The kinds, those with the most integrations first.
pub static CATEGORIES: LazyLock<Vec<&str>> = LazyLock::new(|| {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for name in all().filter_map(|one| one["category"].as_str()) {
        match counts.iter_mut().find(|(known, _)| *known == name) {
            Some((_, count)) => *count += 1,
            None => counts.push((name, 1)),
        }
    }
    counts.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    counts.into_iter().map(|(name, _)| name).collect()
});

/// The id and the secret of this platform at a service.
pub type Keys = (String, String);

pub struct Integrations {
    pub client: Client,
    /// Where services send someone back to: from an integration, and from the
    /// account that an integration is chosen in.
    returns: [String; 2],
    /// Of the services that need no app of their own.
    google: Option<Keys>,
    github: Option<Keys>,
    /// In tests, instead of all services.
    stand_in: Option<String>,
    /// Access is renewed by one at a time: what renews it may work only once.
    renewals: [Mutex<()>; 16],
}

fn setting(name: &str) -> Option<String> {
    var(name).ok().filter(|text| !text.is_empty())
}

fn pair(name: &str) -> Option<Keys> {
    setting(&format!("{name}_CLIENT_ID")).zip(setting(&format!("{name}_CLIENT_SECRET")))
}

fn variable(id: &str) -> String {
    format!("OAUTH_{}", id.to_uppercase().replace('-', "_"))
}

impl Integrations {
    pub fn new(
        returns: [String; 2],
        google: Option<Keys>,
        github: Option<Keys>,
        stand_in: Option<String>,
    ) -> Result<Self, reqwest::Error> {
        let client = Client::builder().user_agent("rigo-api").timeout(SERVICE_TIMEOUT).redirect(Policy::none());
        Ok(Self { client: client.build()?, returns, google, github, stand_in, renewals: Default::default() })
    }

    pub fn from_env() -> Result<Self, reqwest::Error> {
        // Services accept no address that only this machine knows.
        let host = setting("NEXT_PUBLIC_API_URL").or_else(|| setting("API_URL"));
        let host = host.unwrap_or_else(|| "http://127.0.0.1:4000".into());
        let to = |name: &str, path: &str| setting(name).unwrap_or_else(|| format!("{host}/integrations/{path}/callback"));
        let returns = [
            to("INTEGRATIONS_OAUTH_REDIRECT_URI", "oauth"),
            to("INTEGRATIONS_ENHANCED_AUTH_REDIRECT_URI", "enhanced-auth"),
        ];
        Self::new(returns, pair("GOOGLE_INTEGRATIONS").or_else(|| pair("GOOGLE")), pair("GITHUB"), None)
    }

    pub fn address(&self, url: &str) -> String {
        match (&self.stand_in, url.split_once("://")) {
            (Some(host), Some((_, rest))) => format!("{host}/{rest}"),
            _ => url.to_owned(),
        }
    }

    /// The keys in the environment, and what they are called there.
    pub fn from_environment(&self, id: &str, login: &str) -> Option<(String, Keys)> {
        let own = variable(id);
        if let Some(keys) = pair(&own) {
            return Some((format!("{own}_*"), keys));
        }
        let shared = [("accounts.google.com", &self.google, "GOOGLE"), ("github.com", &self.github, "GITHUB")];
        let (_, keys, name) = shared.into_iter().find(|(host, keys, _)| login.contains(host) && keys.is_some())?;
        Some((format!("{name}_CLIENT_ID / {name}_CLIENT_SECRET"), keys.clone()?))
    }
}

/// What a service answered, and whether it is what was asked for.
pub async fn ask(request: RequestBuilder) -> Result<(StatusCode, Value), String> {
    let mut answer = request.send().await.map_err(|error| reason(&error))?;
    let mut bytes = Vec::new();
    while let Some(part) = answer.chunk().await.map_err(|error| reason(&error))? {
        if bytes.len() + part.len() > MAX_SERVICE_ANSWER {
            return Err("the service answered too much".into());
        }
        bytes.extend_from_slice(&part);
    }
    Ok((answer.status(), serde_json::from_slice(&bytes).unwrap_or_default()))
}

/// Without the address, which may have a secret in it.
fn reason(error: &reqwest::Error) -> String {
    if error.is_timeout() { "the service did not answer in time" } else { "the service cannot be reached" }.into()
}

/// Whether a service is there. Only a status is asked for.
pub async fn reach(app: &App, url: &str) -> Result<StatusCode, String> {
    let request = app.integrations.client.head(app.integrations.address(url)).timeout(REACH_TIMEOUT);
    request.send().await.map(|answer| answer.status()).map_err(|error| reason(&error))
}

/// The keys to use for a service: of the workspace, of the platform, or from the
/// environment.
pub async fn keys(app: &App, id: &str, workspace: &str, login: &str) -> Result<Option<Keys>, Failure> {
    const QUERY: &str = "
        SELECT client_id,
          CASE WHEN credentials_format = 'envelope_v1' THEN encode(client_secret_encrypted, 'base64') END AS envelope,
          CASE WHEN credentials_format <> 'envelope_v1' THEN pgp_sym_decrypt(client_secret_encrypted, $3) END AS plain
        FROM oauth_apps
        WHERE integration_id = $1 AND (workspace_id = $2 OR workspace_id IS NULL AND is_global)
        ORDER BY workspace_id IS NULL, created_at DESC LIMIT 1";
    if let Some(row) = app.db.one(QUERY, params![id, workspace, &app.vault.passphrase]).await? {
        let secret = app.vault.read(&app.db, workspace, &row).await?;
        return Ok(row["client_id"].as_str().map(str::to_owned).zip(secret));
    }
    Ok(app.integrations.from_environment(id, login).map(|(_, keys)| keys))
}

/// What a connection has to sign in with.
pub async fn credentials(app: &App, connection: &str, workspace: &str) -> Result<Option<Value>, Failure> {
    const QUERY: &str = "
        SELECT CASE WHEN credentials_format = 'envelope_v1' THEN encode(credentials_encrypted, 'base64') END AS envelope,
          CASE WHEN credentials_format <> 'envelope_v1' THEN pgp_sym_decrypt(credentials_encrypted, $2) END AS plain
        FROM integration_connections WHERE id = $1";
    let row = app.db.one(QUERY, params![connection, &app.vault.passphrase]).await?.unwrap_or_default();
    let text = app.vault.read(&app.db, workspace, &row).await?.unwrap_or_default();
    Ok(Some(serde_json::from_str::<Value>(&text)?).filter(|access| !access.is_null()))
}

/// How someone gives access: at an integration itself, or at an account where
/// what to connect is then chosen.
#[derive(Clone, Copy, PartialEq)]
pub enum Way {
    Direct,
    Account,
}

impl Way {
    fn name(self) -> &'static str {
        match self {
            Self::Direct => "integration",
            Self::Account => "integration account",
        }
    }

    fn back(self, app: &App) -> &str {
        &app.integrations.returns[usize::from(self == Self::Account)]
    }

    /// The name of the app at the service, and how to sign in there.
    pub fn at(self, one: &'static Value) -> Option<(&'static str, &'static Value)> {
        let (id, login) = match self {
            Self::Direct => (&one["id"], &one["oauth2Config"]),
            Self::Account => (&one["enhancedAuth"]["oauthIntegrationKey"], &one["enhancedAuth"]["oauth2Config"]),
        };
        Some((id.as_str()?, login)).filter(|(_, login)| login.is_object())
    }
}

/// Who connects what, and for whom.
#[derive(Clone)]
pub struct Request {
    pub user: Uuid,
    pub workspace: String,
    pub integration: String,
    pub scope: String,
    pub project: Option<String>,
}

const PURPOSE: &str = "integration";

impl Request {
    /// Signs it, for the way through a service and back.
    pub fn sign(&self, app: &App, step: &str) -> Result<(String, String), Failure> {
        let nonce = Uuid::new_v4().simple().to_string();
        let claims = json!({
            "sub": self.user.to_string(), "purpose": PURPOSE, "step": step, "nonce": nonce, "workspace": self.workspace,
            "integration": self.integration, "scope": self.scope, "project": self.project,
        });
        let Value::Object(claims) = claims else { return Err("not claims".into()) };
        Ok((app.tokens.sign(claims, CONSENT_LIFE)?, nonce))
    }

    /// Nothing if it is not of this user, or too old.
    pub fn open(app: &App, token: &str, user: Uuid) -> Option<(Self, String, String)> {
        let claims = app.tokens.open(token, Some(PURPOSE)).filter(|claims| claims["sub"] == user.to_string())?;
        let text = |name: &str| claims[name].as_str().map(str::to_owned);
        let request = Self {
            user,
            workspace: text("workspace")?,
            integration: text("integration")?,
            scope: text("scope")?,
            project: text("project"),
        };
        Some((request, text("step")?, text("nonce")?))
    }
}

/// A secret that only this server can make of the number of a request, so that it
/// need not be remembered.
pub fn verifier(app: &App, nonce: &str) -> String {
    let key = Key::new(HMAC_SHA256, app.vault.passphrase.as_bytes());
    URL_SAFE_NO_PAD.encode(sign(&key, format!("pkce:{nonce}").as_bytes()))
}

/// Where someone gives access. Nothing if there are no keys.
pub async fn consent(app: &App, way: Way, one: &'static Value, request: &Request) -> Result<Option<String>, Failure> {
    let Some((id, login)) = way.at(one) else { return Ok(None) };
    let url = login["authUrl"].as_str().unwrap_or_default();
    let Some((client, _)) = keys(app, id, &request.workspace, url).await? else { return Ok(None) };
    let (state, nonce) = request.sign(app, way.name())?;
    let scopes: Vec<_> = login["scopes"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let mut query = vec![
        ("response_type", "code".to_owned()),
        ("client_id", client),
        ("redirect_uri", way.back(app).to_owned()),
        ("scope", scopes.join(" ")),
        ("state", state),
    ];
    let prompt = login["prompt"].as_str().or((way == Way::Direct).then_some("consent"));
    query.extend(prompt.filter(|prompt| *prompt != "omit").map(|prompt| ("prompt", prompt.to_owned())));
    if way == Way::Account && url.contains("accounts.google.com") {
        query.push(("access_type", "offline".into()));
    }
    for (name, value) in login["extraParams"].as_object().into_iter().flatten() {
        query.retain(|(known, _)| known != name);
        query.push((name, value.as_str().unwrap_or_default().to_owned()));
    }
    if login["pkce"] == true {
        let verifier = verifier(app, &nonce);
        let hashed = login["pkceMethod"] != "plain";
        let challenge = if hashed { URL_SAFE_NO_PAD.encode(digest(&SHA256, verifier.as_bytes())) } else { verifier };
        query.push(("code_challenge", challenge));
        query.push(("code_challenge_method", if hashed { "S256" } else { "plain" }.into()));
    }
    let query: Vec<_> = query.iter().map(|(name, value)| (*name, value.as_str())).collect();
    let sign = if url.contains('?') { '&' } else { '?' };
    Ok(Some(format!("{url}{sign}{}", crate::social::encode(&query))))
}

pub fn not_set_up(app: &App, way: Way, one: &Value, id: &str) -> String {
    let name = variable(id);
    format!(
        "OAuth not configured for {}. Set {name}_CLIENT_ID and {name}_CLIENT_SECRET in .env, or ask an admin to \
         register an OAuth app for \"{id}\". The redirect URI that must be registered with the provider is: {}",
        one["displayName"].as_str().unwrap_or(id),
        way.back(app)
    )
}

/// What a service gave, and the keys that it gave it to.
pub struct Access {
    pub tokens: Value,
    pub keys: Keys,
}

async fn exchange(app: &App, login: &Value, keys: &Keys, mut form: Vec<(&str, &str)>) -> Result<Value, String> {
    let url = app.integrations.address(login["tokenUrl"].as_str().unwrap_or_default());
    let mut request = app.integrations.client.post(url).header("accept", "application/json");
    if login["authorizationMethod"] == "HEADER" {
        let basic = STANDARD.encode(format!("{}:{}", keys.0, keys.1));
        request = request.header("authorization", format!("Basic {basic}"));
    } else {
        form.push(("client_id", &keys.0));
        form.push(("client_secret", &keys.1));
    }
    let (status, tokens) = ask(request.form(&form)).await?;
    let error = tokens["error_description"].as_str().or(tokens["error"].as_str());
    if let Some(error) = error.or_else(|| (tokens["ok"] == false).then_some("it was refused")) {
        return Err(error.chars().take(500).collect());
    }
    if tokens["access_token"].as_str().is_none_or(str::is_empty) {
        return Err(format!("the service gave no access (HTTP {})", status.as_u16()));
    }
    Ok(tokens)
}

/// Turns the code that a service sent into access. The reason why not is for the
/// user.
pub async fn accept(
    app: &App,
    one: &'static Value,
    request: &Request,
    (step, nonce): (&str, &str),
    code: &str,
) -> Result<Result<(Way, Access), String>, Failure> {
    let way = if step == Way::Direct.name() { Way::Direct } else { Way::Account };
    let Some((id, login)) = way.at(one).filter(|_| step == way.name()) else { return Ok(Err("Invalid state".into())) };
    let url = login["authUrl"].as_str().unwrap_or_default();
    let Some(keys) = keys(app, id, &request.workspace, url).await? else {
        return Ok(Err(not_set_up(app, way, one, id)));
    };
    let verifier = verifier(app, nonce);
    let mut form = vec![("grant_type", "authorization_code"), ("code", code), ("redirect_uri", way.back(app))];
    if login["pkce"] == true {
        form.push(("code_verifier", &verifier));
    }
    Ok(exchange(app, login, &keys, form).await.map(|tokens| (way, Access { tokens, keys })))
}

/// Gets new access with what was given for that.
pub async fn renew(app: &App, login: &Value, keys: &Keys, refresh: &str) -> Result<Value, String> {
    exchange(app, login, keys, vec![("grant_type", "refresh_token"), ("refresh_token", refresh)]).await
}

/// When access ends, if the service said so.
pub fn expiry(tokens: &Value) -> Option<String> {
    let at = match tokens["expires_in"].as_i64() {
        Some(seconds) => Utc::now().checked_add_signed(chrono::TimeDelta::try_seconds(seconds)?)?,
        None => chrono::DateTime::from_timestamp(tokens["expires_at"].as_i64()?, 0)?,
    };
    Some(at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

/// What is saved about a service that somebody connected.
pub struct Connection<'a> {
    pub request: &'a Request,
    pub integration: &'a str,
    pub kind: &'a str,
    pub credentials: &'a Value,
    pub name: Option<&'a str>,
    pub more: Value,
    /// Whether it takes the place of what the user had there.
    pub replace: bool,
}

async fn encrypt(app: &App, workspace: &str, credentials: &Value) -> Result<(&'static str, String), Failure> {
    let text = credentials.to_string();
    if app.vault.envelope {
        return Ok(("envelope_v1", app.vault.encrypt(&app.db, workspace, &text).await?));
    }
    Ok(("pgp_sym", text))
}

pub async fn save(app: &App, new: &Connection<'_>) -> Result<Value, Failure> {
    const QUERY: &str = "
        WITH old AS (
          DELETE FROM integration_connections
          WHERE $12::bool AND user_id = $2 AND integration_id = $3 AND workspace_id = $1
            AND scope = $4 AND project_id IS NOT DISTINCT FROM $5::uuid)
        INSERT INTO integration_connections (workspace_id, user_id, integration_id, scope, project_id, auth_type,
          credentials_encrypted, credentials_format, display_name, metadata, status)
        VALUES ($1, $2, $3::text, $4, $5::uuid, $6,
          CASE WHEN $8 = 'envelope_v1' THEN decode($7, 'base64') ELSE pgp_sym_encrypt($7, $9) END, $8::text, $10, $11,
          'active')
        RETURNING id, integration_id, display_name, scope, status, created_at";
    let Request { user, workspace, scope, project, .. } = new.request;
    let (format, text) = encrypt(app, workspace, new.credentials).await?;
    let values = params![
        workspace, *user, new.integration, scope, project.clone(), new.kind, text, format, &app.vault.passphrase,
        new.name, crate::db::json(&new.more), new.replace,
    ];
    Ok(app.db.one(QUERY, values).await?.ok_or("nothing was saved")?)
}

/// For whom access is wanted.
pub struct Owner<'a> {
    /// Nobody, for visitors of an app.
    pub user: Option<Uuid>,
    pub workspace: &'a str,
    pub project: Option<Uuid>,
}

/// What gives access to a service, and the id of it. That of the user comes
/// before that of the project, and that before what the workspace shares.
pub async fn read(app: &App, id: &str, owner: &Owner<'_>) -> Result<Option<(String, Value)>, Failure> {
    const QUERY: &str = "
        SELECT id,
          CASE WHEN credentials_format = 'envelope_v1' THEN encode(credentials_encrypted, 'base64') END AS envelope,
          CASE WHEN credentials_format <> 'envelope_v1' THEN pgp_sym_decrypt(credentials_encrypted, $4) END AS plain
        FROM integration_connections
        WHERE integration_id = $1 AND workspace_id = $2 AND status = 'active' 
          AND (scope = 'user' AND user_id = $3 OR scope = 'project' AND project_id = $5 OR scope = 'workspace')
        ORDER BY CASE scope::text WHEN 'user' THEN 0 WHEN 'project' THEN 1 ELSE 2 END, updated_at DESC LIMIT 1";
    let values = params![id, owner.workspace, owner.user, &app.vault.passphrase, owner.project];
    let Some(row) = app.db.one(QUERY, values).await? else { return Ok(None) };
    let text = app.vault.read(&app.db, owner.workspace, &row).await?.unwrap_or_default();
    Ok(Some((row["id"].as_str().unwrap_or_default().to_owned(), serde_json::from_str(&text)?)))
}

pub async fn change(app: &App, connection: &str, workspace: &str, credentials: &Value) -> Result<(), Failure> {
    const QUERY: &str = "
        UPDATE integration_connections SET credentials_format = $3::text, updated_at = now(), credentials_encrypted =
          CASE WHEN $3 = 'envelope_v1' THEN decode($2, 'base64') ELSE pgp_sym_encrypt($2, $4) END
        WHERE id = $1";
    let (format, text) = encrypt(app, workspace, credentials).await?;
    app.db.all(QUERY, params![connection, text, format, &app.vault.passphrase]).await?;
    Ok(())
}

/// Whether access has ended, or will before it can be used.
fn is_old(access: &Value) -> bool {
    let ends = access["claimed_at"].as_i64().unwrap_or(0).saturating_add(access["expires_in"].as_i64().unwrap_or(3600));
    access["refresh_token"].is_string() && ends < Utc::now().timestamp() + 5 * 60
}

/// What gives access to a service, which is renewed if it has to be.
pub async fn fresh(app: &App, one: &Value, owner: &Owner<'_>) -> Result<Option<Value>, Failure> {
    let id = one["id"].as_str().unwrap_or_default();
    let Some((connection, access)) = read(app, id, owner).await? else { return Ok(None) };
    if one["authType"] != "oauth2" || !is_old(&access) {
        return Ok(Some(access));
    }
    let number = connection.bytes().fold(0, |sum: usize, byte| sum.wrapping_add(byte.into()));
    let _renewing = app.integrations.renewals[number % app.integrations.renewals.len()].lock().await;
    // Another request may have done it.
    let Some((connection, mut access)) = read(app, id, owner).await? else { return Ok(None) };
    if !is_old(&access) {
        return Ok(Some(access));
    }
    let text = |name: &str| access[name].as_str().unwrap_or_default().to_owned();
    match renew(app, &one["oauth2Config"], &(text("client_id"), text("client_secret")), &text("refresh_token")).await {
        Ok(tokens) => {
            access["claimed_at"] = Utc::now().timestamp().into();
            for name in ["access_token", "refresh_token", "expires_in"] {
                if !tokens[name].is_null() {
                    access[name] = tokens[name].clone();
                }
            }
            if !access["data"].is_object() {
                access["data"] = json!({});
            }
            for (name, value) in tokens.as_object().into_iter().flatten() {
                access["data"][name] = value.clone();
            }
            change(app, &connection, owner.workspace, &access).await?;
        }
        // The service will say what is wrong.
        Err(error) => tracing::warn!("cannot renew access to {id}: {error}"),
    }
    Ok(Some(access))
}

/// What is connected to a project changed: its server gets other variables.
pub fn changed(app: &crate::Shared, project: &str, user: Uuid) {
    let Ok(project) = project.parse::<Uuid>() else { return };
    if app.previews.find(project).is_none() {
        return;
    }
    let app = std::sync::Arc::clone(app);
    tokio::spawn(async move {
        // Why it did not start is in its own log.
        let _ = crate::preview::restart(&app, project, Some(user)).await;
    });
}

/// Which integrations have keys in the environment, and where.
pub fn in_environment(app: &App) -> HashMap<&'static str, (String, String)> {
    let known = all().filter(|one| one["authType"] == "oauth2").filter_map(|one| {
        let id = one["id"].as_str()?;
        let (source, keys) = app.integrations.from_environment(id, one["oauth2Config"]["authUrl"].as_str()?)?;
        Some((id, (source, keys.0)))
    });
    known.collect()
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_whole() {
        assert!(all().count() >= 200);
        for (id, one) in ALL.iter() {
            assert_eq!(one["id"], **id);
            let kind = one["authType"].as_str().unwrap();
            assert!(["oauth2", "secret_text", "custom_auth", "basic_auth", "none"].contains(&kind), "{id}");
            for way in [Way::Direct, Way::Account] {
                let Some((_, login)) = way.at(one) else { continue };
                for url in ["authUrl", "tokenUrl"] {
                    assert!(login[url].as_str().unwrap().starts_with("https://"), "{id}");
                }
            }
            assert!(Way::Direct.at(one).is_none() || kind == "oauth2", "{id}");
        }
        assert_eq!(CATEGORIES[0], "ai_ml");
    }

    #[test]
    fn ends_of_access() {
        assert_eq!(expiry(&json!({ "expires_at": 0 })).as_deref(), Some("1970-01-01T00:00:00.000Z"));
        assert!(expiry(&json!({ "expires_in": 60 })).is_some());
        assert!(expiry(&json!({})).is_none() && expiry(&json!({ "expires_in": i64::MAX })).is_none());
    }
}
