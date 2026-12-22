//! The DNS records of the domain that sites are published on, at Cloudflare.

use reqwest::{Client, Method, redirect::Policy};
use rigo_common::db::Error;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    App,
    http::Failure,
    limits::{CLOUDFLARE_TIMEOUT, MAX_CLOUDFLARE_ANSWER, MAX_WILDCARDS},
    params,
};

/// Before a token that is encrypted. The first ones were saved without it.
const SEALED: &str = "enc:v1:";
const MISSING: &str = "CF_API_TOKEN and CF_ZONE_ID are not set. Re-run setup-server.sh or set them in .env after \
                       `cloudflared tunnel login`.";

pub struct Cloudflare {
    client: Client,
    url: String,
    /// When no admin saved another one.
    pub token: Option<String>,
    pub zone: Option<String>,
    pub tunnel: Option<String>,
    /// Of the platform. Sites are on names below it.
    pub domain: String,
}

/// The token to use, and where it is from.
pub struct Token {
    pub text: Option<String>,
    pub source: &'static str,
    /// Another one was saved, with another key.
    pub unreadable: bool,
}

/// Whether certificates for `*.a.example.com` can be made.
#[derive(Clone, Copy, PartialEq)]
pub enum Certificates {
    Enabled,
    Absent,
    /// The token may not ask.
    Unknown,
}

impl Certificates {
    pub fn name(self) -> &'static str {
        match self {
            Self::Enabled => "enabled",
            Self::Absent => "absent",
            Self::Unknown => "undetectable",
        }
    }
}

pub struct Zone {
    pub name: String,
    pub plan: &'static str,
    pub certificates: Certificates,
}

/// Why the zone is not known.
pub enum NoZone {
    NotSetUp,
    Failed(String),
}

impl NoZone {
    pub fn text(&self) -> &str {
        match self {
            Self::NotSetUp => MISSING,
            Self::Failed(text) => text,
        }
    }
}

/// What happened to a record.
#[derive(Debug, PartialEq)]
pub enum Change {
    Created,
    Updated,
    Nothing,
}

pub async fn setting(app: &App, key: &str) -> Result<Option<String>, Failure> {
    let row = app.db.one("SELECT value FROM platform_settings WHERE key = $1", params![key]).await?;
    Ok(row.and_then(|row| row["value"].as_str().filter(|value| !value.is_empty()).map(str::to_owned)))
}

pub async fn set_setting(app: &App, key: &str, value: &str, user: Uuid) -> Result<(), Error> {
    const QUERY: &str = "
        INSERT INTO platform_settings (key, value, updated_by) VALUES ($1, $2, $3)
        ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = now(), updated_by = excluded.updated_by";
    app.db.all(QUERY, params![key, value, user]).await.map(|_| ())
}

pub async fn token(app: &App) -> Result<Token, Failure> {
    let mut unreadable = false;
    if let Some(saved) = setting(app, "cf_api_token").await? {
        let text = match saved.strip_prefix(SEALED) {
            Some(sealed) => app.vault.unseal(sealed),
            None => Ok(saved),
        };
        match text {
            Ok(text) if !text.is_empty() => {
                return Ok(Token { text: Some(text), source: "platform_settings", unreadable });
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!("cannot read the saved token of Cloudflare: {error:#}");
                unreadable = true;
            }
        }
    }
    let text = app.cloudflare.token.clone();
    Ok(Token { source: if text.is_some() { "env" } else { "none" }, text, unreadable })
}

pub async fn save_token(app: &App, token: &str, user: Uuid) -> Result<(), Error> {
    set_setting(app, "cf_api_token", &format!("{SEALED}{}", app.vault.seal(token)?), user).await
}

impl Cloudflare {
    pub fn new(
        url: &str,
        [token, zone, tunnel, domain]: [String; 4],
    ) -> Result<Self, reqwest::Error> {
        let client = Client::builder().timeout(CLOUDFLARE_TIMEOUT).redirect(Policy::none()).build()?;
        let some = |text: String| Some(text).filter(|text| !text.is_empty());
        Ok(Self { client, url: url.into(), token: some(token), zone: some(zone), tunnel: some(tunnel), domain })
    }

    /// What it answers, or why it does not.
    async fn ask(&self, token: &str, method: Method, path: &str, body: Option<Value>) -> Result<Value, String> {
        let unreachable = |_| "fetch failed".to_owned();
        let mut request = self.client.request(method.clone(), format!("{}{path}", self.url)).bearer_auth(token);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let mut answer = request.send().await.map_err(unreachable)?;
        let status = answer.status();
        let mut bytes = Vec::new();
        while let Some(part) = answer.chunk().await.map_err(unreachable)? {
            if bytes.len() + part.len() > MAX_CLOUDFLARE_ANSWER {
                return Err("the answer is too long".into());
            }
            bytes.extend_from_slice(&part);
        }
        let body: Value = serde_json::from_slice(&bytes).unwrap_or_default();
        if status.is_success() && body["success"] != false {
            return Ok(body["result"].clone());
        }
        let errors = body["errors"].as_array().into_iter().flatten();
        let errors: Vec<_> = errors.filter_map(|error| error["message"].as_str()).collect();
        let text = if errors.is_empty() { format!("HTTP {}", status.as_u16()) } else { errors.join("; ") };
        Err(format!("{method}: {}", text.chars().take(500).collect::<String>()))
    }

    /// Whether the token works at all.
    pub async fn check(&self, token: &str) -> Result<(), String> {
        self.ask(token, Method::GET, "/user/tokens/verify", None).await.map(|_| ())
    }

    pub async fn certificates(&self, token: &str, zone: &str) -> Certificates {
        let path = format!("/zones/{zone}/ssl/certificate_packs?status=active");
        match self.ask(token, Method::GET, &path, None).await {
            Ok(Value::Array(packs)) if packs.iter().any(|pack| pack["type"] == "advanced") => Certificates::Enabled,
            Ok(Value::Array(_)) => Certificates::Absent,
            _ => Certificates::Unknown,
        }
    }

    pub async fn zone(&self, token: Option<&str>) -> Result<Zone, NoZone> {
        let (Some(token), Some(id)) = (token, &self.zone) else { return Err(NoZone::NotSetUp) };
        let path = format!("/zones/{id}");
        let (zone, certificates) =
            tokio::join!(self.ask(token, Method::GET, &path, None), self.certificates(token, id));
        let zone = zone.map_err(|error| NoZone::Failed(format!("Cloudflare zone lookup failed: {error}")))?;
        let Some(name) = zone["name"].as_str().filter(|name| !name.is_empty()) else {
            return Err(NoZone::Failed("Cloudflare zone lookup failed: it has no name".into()));
        };
        let plan = zone["plan"]["legacy_id"].as_str();
        let plan = ["free", "pro", "business", "enterprise"].into_iter().find(|name| Some(*name) == plan);
        Ok(Zone { name: name.to_owned(), plan: plan.unwrap_or("unknown"), certificates })
    }

    /// All names that start with `*`, which stand for many.
    pub async fn wildcards(&self, token: Option<&str>) -> Result<Vec<Value>, String> {
        let (Some(token), Some(id)) = (token, &self.zone) else { return Ok(Vec::new()) };
        let path = format!("/zones/{id}/dns_records?type=CNAME&per_page={MAX_WILDCARDS}");
        let Value::Array(records) = self.ask(token, Method::GET, &path, None).await? else { return Ok(Vec::new()) };
        let records = records.into_iter().filter(|one| one["name"].as_str().is_some_and(|name| name.starts_with('*')));
        Ok(records
            .map(|one| {
                json!({
                    "hostname": one["name"], "target": one["content"], "proxied": one["proxied"],
                    "modifiedOn": one["modified_on"],
                })
            })
            .collect())
    }

    /// The id and the target of the record with a name.
    async fn find(&self, token: &str, records: &str, name: &str) -> Result<Option<(String, String)>, String> {
        // Names have no other sign that means something in an address.
        let path = format!("{records}?type=CNAME&name={}", name.replace('*', "%2A"));
        let found = self.ask(token, Method::GET, &path, None).await?;
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        Ok(found.get(0).map(|record| (text(&record["id"]), text(&record["content"]))))
    }

    /// Where a name points to.
    pub async fn target(&self, token: Option<&str>, name: &str) -> Option<String> {
        let (token, zone) = (token?, self.zone.as_ref()?);
        self.find(token, &format!("/zones/{zone}/dns_records"), name).await.ok()?.map(|(_, target)| target)
    }

    /// Makes a name point to the tunnel.
    pub async fn point(&self, token: Option<&str>, name: &str, target: &str) -> Result<Change, String> {
        let (Some(token), Some(zone)) = (token, &self.zone) else { return Err(MISSING.into()) };
        let records = format!("/zones/{zone}/dns_records");
        match self.find(token, &records, name).await? {
            Some((_, old)) if old == target => Ok(Change::Nothing),
            Some((id, _)) => {
                let body = json!({ "content": target, "proxied": true });
                self.ask(token, Method::PATCH, &format!("{records}/{id}"), Some(body)).await?;
                Ok(Change::Updated)
            }
            None => {
                let body = json!({ "type": "CNAME", "name": name, "content": target, "proxied": true, "ttl": 1 });
                self.ask(token, Method::POST, &records, Some(body)).await?;
                Ok(Change::Created)
            }
        }
    }

    /// Whether there was a record to remove.
    pub async fn remove(&self, token: Option<&str>, name: &str) -> Result<bool, String> {
        let (Some(token), Some(zone)) = (token, &self.zone) else { return Ok(false) };
        let records = format!("/zones/{zone}/dns_records");
        let Some((id, _)) = self.find(token, &records, name).await? else { return Ok(false) };
        self.ask(token, Method::DELETE, &format!("{records}/{id}"), None).await?;
        Ok(true)
    }
}
