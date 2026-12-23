//! Servers that are saved, and what gives access to them.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use aws_lc_rs::digest::{SHA256, digest};
use chrono::Utc;
use reqwest::{Method, Url};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{Error, Server, Way, data, read};
use crate::{
    App,
    http::Failure,
    integrations::verifier,
    limits::{CONSENT_LIFE, SERVICE_TIMEOUT},
    params,
};

/// Seconds before its end that access is renewed.
const EARLY: i64 = 60;

/// How to reach a saved server, or why it cannot be reached. `renew` gets new
/// access even if there seems to be some. Programs hear who the user is.
pub async fn way(app: &App, id: &str, user: Option<Uuid>, renew: bool) -> Result<Result<Way, Error>, Failure> {
    const QUERY: &str = "
        SELECT project_id, created_by, transport_type::text AS kind, server_url, server_command, server_args, auth_type::text AS auth,
          CASE WHEN transport_type = 'stdio' THEN pgp_sym_decrypt(server_env_encrypted, $2) END AS env,
          CASE WHEN auth_type <> 'none' THEN pgp_sym_decrypt(credentials_encrypted, $2) END AS credentials
        FROM mcp_connectors WHERE id = $1";
    let Some(row) = app.db.one(QUERY, params![id, &app.vault.passphrase]).await? else {
        return Ok(Err("Connector not found".into()));
    };
    let text = |name: &str| row[name].as_str().unwrap_or_default();
    let secret = |name: &str| serde_json::from_str::<Value>(text(name)).unwrap_or_default();
    // Only this platform adds programs.
    if row["kind"] == "stdio" {
        if text("server_command") == "builtin:data" {
            let project = Uuid::parse_str(text("project_id")).ok();
            return Ok(Ok(Way::Data { project, owner: text("created_by").to_owned() }));
        }
        let args = row["server_args"].as_array().into_iter().flatten().filter_map(Value::as_str);
        let env = secret("env");
        let env = env.as_object().into_iter().flatten();
        let env = env.filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())));
        // `rigo-notebooks` uses it in place of whatever the AI or a page says.
        let user = ("NOTEBOOKLM_USER".to_owned(), user.map(|user| user.to_string()).unwrap_or_default());
        return Ok(Ok(Way::Program {
            command: text("server_command").to_owned(),
            args: args.map(str::to_owned).collect(),
            env: env.chain([user]).collect(),
        }));
    }
    let known = secret("credentials");
    let given = |name: &str| known[name].as_str().filter(|text| !text.is_empty());
    let header = match text("auth") {
        "bearer_token" => given("token").map(|token| ("authorization".to_owned(), format!("Bearer {token}"))),
        "api_key" => given("apiKey").map(|key| (given("header").unwrap_or("X-API-Key").to_owned(), key.to_owned())),
        "oauth2" => match token(app, id, known, renew).await? {
            Some(token) => Some(("authorization".to_owned(), format!("Bearer {token}"))),
            None => {
                let why = "OAuth credentials missing or expired. Please re-authenticate by connecting via OAuth again.";
                return Ok(Err(Error { reason: why.into(), status: Some(401), ..Error::default() }));
            }
        },
        _ => None,
    };
    let (url, headers) = (text("server_url").to_owned(), header.into_iter().collect());
    Ok(Ok(if row["kind"] == "http_sse" { Way::Events { url, headers } } else { Way::Http { url, headers } }))
}

/// Connects to a saved server, `renew` with new access.
pub async fn open(app: &App, id: &str, user: Option<Uuid>, renew: bool) -> Result<Result<Server, Error>, Failure> {
    let opened = match way(app, id, user, renew).await? {
        Ok(way) => Server::open(&app.mcp, way, "doable").await,
        Err(error) => return Ok(Err(error)),
    };
    // Access may have ended before it was said to.
    if !renew && opened.as_ref().is_err_and(|error| error.status == Some(401))
        && let Ok(way @ (Way::Http { .. } | Way::Events { .. })) = way(app, id, user, true).await?
    {
        return Ok(Server::open(&app.mcp, way, "doable").await);
    }
    Ok(opened)
}

/// Those that someone may use in a project, with the tools that they had when
/// they were tried out.
pub async fn usable(app: &App, workspace: Uuid, project: Uuid, user: Option<Uuid>) -> Result<Vec<Value>, Failure> {
    const QUERY: &str = "
        SELECT id, name, capabilities_cache->'tools'->'list' AS tools FROM mcp_connectors
        WHERE workspace_id = $1 AND status = 'active'
          AND (scope = 'workspace' OR scope = 'project' AND project_id = $2 OR scope = 'user' AND created_by = $3)
        ORDER BY scope, name, id";
    Ok(app.db.all(QUERY, params![workspace, project, user]).await?)
}

/// Uses a tool of a saved server.
pub async fn call(
    app: &App, id: &str, user: Option<Uuid>, tool: &str, arguments: &Value,
) -> Result<Result<Value, Error>, Failure> {
    let mut renew = false;
    loop {
        let way = match way(app, id, user, renew).await? {
            Ok(way) => way,
            Err(error) => return Ok(Err(error)),
        };
        if let Way::Data { project, owner } = way {
            return Ok(data::call(app, project, &owner, tool, arguments).await);
        }
        let again = !renew && !matches!(way, Way::Program { .. });
        let answer = async { Server::open(&app.mcp, way, "doable").await?.call(tool, arguments).await }.await;
        if again && answer.as_ref().is_err_and(|error| error.status == Some(401)) {
            renew = true;
            continue;
        }
        return Ok(answer);
    }
}

fn is_over(known: &Value) -> bool {
    let number = |name: &str| known[name].as_f64().filter(|number| *number > 0.0);
    let end = number("obtained_at").zip(number("expires_in")).map(|(from, seconds)| from / 1000.0 + seconds);
    end.is_some_and(|end| Utc::now().timestamp() as f64 >= end - EARLY as f64)
}

async fn token(app: &App, id: &str, known: Value, renew: bool) -> Result<Option<String>, Failure> {
    const QUERY: &str = "SELECT pgp_sym_decrypt(credentials_encrypted, $2) AS text FROM mcp_connectors WHERE id = $1";
    let current = |known: &Value| known["access_token"].as_str().filter(|text| !text.is_empty()).map(str::to_owned);
    if !renew && !is_over(&known) && let Some(token) = current(&known) {
        return Ok(Some(token));
    }
    let slot = id.bytes().fold(0, |sum: usize, byte| sum.wrapping_mul(31).wrapping_add(byte.into()));
    let _one = app.mcp.renewals[slot % app.mcp.renewals.len()].lock().await;
    // Someone else may have just done it.
    let row = app.db.one(QUERY, params![id, &app.vault.passphrase]).await?;
    let text = row.as_ref().and_then(|row| row["text"].as_str()).unwrap_or("null");
    let mut now: Value = serde_json::from_str(text)?;
    if now["access_token"] != known["access_token"] && !is_over(&now) {
        return Ok(current(&now));
    }
    let given = |name: &str| now[name].as_str().filter(|text| !text.is_empty());
    let Some((refresh, endpoint)) = given("refresh_token").zip(given("token_endpoint")) else {
        return Ok(current(&now));
    };
    let mut form = vec![("grant_type", "refresh_token"), ("refresh_token", refresh)];
    form.extend(given("client_id").map(|client| ("client_id", client)));
    let tokens = match exchange(app, endpoint, &form).await {
        Ok(tokens) => tokens,
        // The server says so itself, then.
        Err(error) => {
            tracing::warn!("cannot renew the access to server {id}: {error}");
            return Ok(current(&now));
        }
    };
    let Some(saved) = now.as_object_mut() else { return Ok(None) };
    take(saved, &tokens);
    save(app, id, &now).await?;
    Ok(current(&now))
}

/// Keeps what a server gave, and what it gave before if it did not say.
fn take(saved: &mut Map<String, Value>, tokens: &Value) {
    for name in ["access_token", "refresh_token", "token_type", "expires_in", "scope"] {
        if !tokens[name].is_null() {
            saved.insert(name.into(), tokens[name].clone());
        }
    }
    saved.insert("obtained_at".into(), Utc::now().timestamp_millis().into());
}

async fn save(app: &App, id: &str, credentials: &Value) -> Result<(), Failure> {
    const QUERY: &str = "
        UPDATE mcp_connectors
        SET credentials_encrypted = pgp_sym_encrypt($2, $3), auth_type = 'oauth2', error_message = NULL,
          updated_at = now()
        WHERE id = $1";
    app.db.all(QUERY, params![id, credentials.to_string(), &app.vault.passphrase]).await?;
    Ok(())
}

async fn post(app: &App, url: &str, what: &str, body: Result<&Value, &[(&str, &str)]>) -> Result<Value, Error> {
    let request = app.mcp.request(Method::POST, url)?.timeout(SERVICE_TIMEOUT).header("accept", "application/json");
    let answer = match body {
        Ok(json) => request.json(json),
        Err(form) => request.form(form),
    };
    let answer = answer.send().await?;
    let status = answer.status();
    let bytes = read(answer).await?;
    if !status.is_success() {
        let text: String = String::from_utf8_lossy(&bytes).chars().take(500).collect();
        return Err(format!("{what} failed ({}): {text}", status.as_u16()).into());
    }
    serde_json::from_slice(&bytes).map_err(|_| format!("{what} failed: the answer is not JSON").into())
}

async fn exchange(app: &App, url: &str, form: &[(&str, &str)]) -> Result<Value, Error> {
    let tokens = post(app, url, "Token exchange", Err(form)).await?;
    if tokens["access_token"].as_str().is_none_or(str::is_empty) {
        return Err("Token response missing access_token".into());
    }
    Ok(tokens)
}

/// Someone who gives access to a server.
pub struct Consent {
    pub user: Uuid,
    pub workspace: String,
    /// The server, if it is saved already.
    pub connector: Option<String>,
    pub name: Option<String>,
    pub url: String,
    pub token_url: String,
    pub client: Option<String>,
}

const PURPOSE: &str = "mcp";

/// Where a server lets people give access to it.
pub struct Endpoints<'a> {
    pub authorize: &'a str,
    pub register: Option<&'a str>,
    pub scopes: Vec<&'a str>,
}

impl Consent {
    /// Where someone gives access.
    pub async fn ask(mut self, app: &App, at: Endpoints<'_>) -> Result<Result<String, Error>, Failure> {
        // A browser opens this one.
        let mut url = match Url::parse(at.authorize) {
            Ok(url) if matches!(url.scheme(), "https" | "http") => url,
            _ => return Ok(Err("the server named no address to sign in at".into())),
        };
        if self.client.is_none()
            && let Some(register) = at.register
        {
            let body = json!({
                "client_name": "Doable", "redirect_uris": [app.mcp.returns],
                "grant_types": ["authorization_code", "refresh_token"], "response_types": ["code"],
                "token_endpoint_auth_method": "none",
            });
            let made = match post(app, register, "Dynamic client registration", Ok(&body)).await {
                Ok(made) => made,
                Err(error) => return Ok(Err(error)),
            };
            let Some(client) = made["client_id"].as_str() else {
                return Ok(Err("Client registration response missing client_id".into()));
            };
            self.client = Some(client.to_owned());
        }
        let nonce = Uuid::new_v4().simple().to_string();
        let claims = json!({
            "sub": self.user.to_string(), "purpose": PURPOSE, "nonce": nonce, "workspace": self.workspace,
            "connector": self.connector, "name": self.name, "url": self.url, "token_url": self.token_url,
            "client": self.client,
        });
        let Value::Object(claims) = claims else { return Err("not claims".into()) };
        let state = app.tokens.sign(claims, CONSENT_LIFE)?;
        let challenge = URL_SAFE_NO_PAD.encode(digest(&SHA256, verifier(app, &nonce).as_bytes()));
        let mut query = url.query_pairs_mut();
        query.append_pair("response_type", "code");
        if let Some(client) = &self.client {
            query.append_pair("client_id", client);
        }
        query.append_pair("redirect_uri", &app.mcp.returns).append_pair("state", &state);
        query.append_pair("code_challenge", &challenge).append_pair("code_challenge_method", "S256");
        if !at.scopes.is_empty() {
            query.append_pair("scope", &at.scopes.join(" "));
        }
        // Which server the access is for (RFC 8707).
        query.append_pair("resource", &self.url);
        drop(query);
        Ok(Ok(url.into()))
    }

    /// Nothing if it is not of this user, or too old.
    pub fn open(app: &App, state: &str, user: Uuid) -> Option<(Self, String)> {
        let claims = app.tokens.open(state, Some(PURPOSE)).filter(|claims| claims["sub"] == user.to_string())?;
        let text = |name: &str| claims[name].as_str().map(str::to_owned);
        let consent = Self {
            user,
            workspace: text("workspace")?,
            connector: text("connector"),
            name: text("name"),
            url: text("url")?,
            token_url: text("token_url")?,
            client: text("client"),
        };
        Some((consent, text("nonce")?))
    }

    /// Turns the code that a server sent into what is to be saved.
    pub async fn accept(&self, app: &App, nonce: &str, code: &str) -> Result<Value, Error> {
        let verifier = verifier(app, nonce);
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", &app.mcp.returns),
            ("code_verifier", &verifier),
            ("resource", &self.url),
        ];
        form.extend(self.client.as_deref().map(|client| ("client_id", client)));
        let tokens = exchange(app, &self.token_url, &form).await?;
        let mut saved = Map::new();
        take(&mut saved, &tokens);
        // For renewing it.
        saved.insert("token_endpoint".into(), self.token_url.as_str().into());
        saved.insert("client_id".into(), self.client.clone().into());
        Ok(saved.into())
    }
}

/// Keeps access that someone gave.
pub async fn keep(app: &App, id: &str, credentials: &Value) -> Result<(), Failure> {
    save(app, id, credentials).await
}

/// Tries a server, and saves whether it works and what its tools are.
pub async fn check(app: &App, id: &str) -> Result<Result<Vec<Value>, Error>, Failure> {
    const QUERY: &str = "
        UPDATE mcp_connectors
        SET status = $2::text, error_message = $3, capabilities_cache = $4, updated_at = now(),
          last_connected_at = CASE WHEN $2 = 'active' THEN now() ELSE last_connected_at END
        WHERE id = $1";
    let found = match open(app, id, None, false).await? {
        Ok(mut server) => server.tools().await,
        Err(error) => Err(error),
    };
    let values = match &found {
        Ok(tools) => {
            let list = summaries(tools);
            let cache = json!({ "tools": { "count": list.len(), "list": list } });
            params![id, "active", None::<&str>, crate::db::json(&cache)]
        }
        Err(error) => params![id, "error", error.reason.as_str(), None::<&str>],
    };
    app.db.all(QUERY, values).await?;
    Ok(found)
}

/// What people see of tools.
pub fn summaries(tools: &[Value]) -> Vec<Value> {
    let show = |tool: &Value| {
        let known = ["name", "description"].into_iter().filter(|name| !tool[*name].is_null());
        known.map(|name| (name.to_owned(), tool[name].clone())).collect::<Map<_, _>>().into()
    };
    tools.iter().map(show).collect()
}
