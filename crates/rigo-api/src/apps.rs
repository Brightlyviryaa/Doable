//! What the apps that users make may ask of this platform while they run: in a
//! preview with a token for some minutes, or published with a key.

use std::time::{Duration, Instant};

use aws_lc_rs::digest::{SHA256, digest};
use axum::{
    extract::FromRequestParts,
    http::{HeaderMap, HeaderName, header, request::Parts},
};
use reqwest::Url;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    App, Shared,
    http::{Failure, refuse},
    params,
    rate::{Budget, Limiter},
};

/// Calls in a minute, of all that use a project together.
const CALLS: u32 = 600;
const SERVER_CALLS: u32 = 1200;

/// Counts the calls of each project.
pub fn limiter() -> Limiter {
    Limiter::new(CALLS, Duration::from_secs(60))
}

/// The app that asks.
pub struct Caller {
    pub project: Uuid,
    pub workspace: Uuid,
    /// Who has the preview open or made the key, whose connections it may use.
    pub user: Option<Uuid>,
    /// Whether it is a server of its own, which can say who uses it.
    pub server: bool,
    /// The only tools that it may use, if it has a key that says so.
    tools: Option<Vec<String>>,
    /// Calls in a minute. `None` when the project is not limited.
    limit: Option<u32>,
}

pub fn deny<T>(status: u16, code: &str, message: &str) -> Result<T, Failure> {
    refuse(status, json!({ "success": false, "error": { "code": code, "message": message } }))
}

/// A host without what comes before and after it.
fn host(origin: &str) -> &str {
    let host = origin.strip_prefix("https://").or_else(|| origin.strip_prefix("http://")).unwrap_or(origin);
    match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|byte| byte.is_ascii_digit()) => name,
        _ => host,
    }
}

/// A key that is in a web page is only good for the sites that it was made for.
fn check_origin(allowed: &[&str], headers: &HeaderMap) -> Result<(), Failure> {
    let text = |name: HeaderName| headers.get(name).and_then(|value| value.to_str().ok()).filter(|text| !text.is_empty());
    let referer = || Some(Url::parse(text(header::REFERER)?).ok()?.origin().ascii_serialization());
    let Some(origin) = text(header::ORIGIN).map(str::to_owned).or_else(referer) else {
        let why = "This API key requires browser origin. Use a server-tier key for backend calls.";
        return deny(403, "ORIGIN_REQUIRED", why);
    };
    let from = host(&origin);
    let matches = |site: &&str| {
        let site = host(site);
        let site = site.strip_prefix("*.").unwrap_or(site);
        from == site || from.strip_suffix(site).is_some_and(|sub| !site.is_empty() && sub.ends_with('.'))
    };
    if allowed.iter().any(matches) {
        return Ok(());
    }
    deny(403, "ORIGIN_NOT_ALLOWED", &format!("Request origin \"{from}\" is not in this key's allowed origins."))
}

fn strings(value: &Value) -> Option<Vec<&str>> {
    Some(value.as_array()?.iter().filter_map(Value::as_str).collect())
}

impl FromRequestParts<Shared> for Caller {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &Shared) -> Result<Self, Failure> {
        const UNAUTHORIZED: &str = "UNAUTHORIZED";
        let given = parts.headers.get(header::AUTHORIZATION).and_then(|value| value.to_str().ok());
        let Some(token) = given.and_then(|text| text.strip_prefix("Bearer ")) else {
            return deny(401, UNAUTHORIZED, "Missing Authorization: Bearer <token>");
        };
        if token.starts_with("dpk_") {
            const QUERY: &str = "
                WITH used AS (
                  UPDATE project_api_keys SET last_used_at = now()
                  WHERE key_hash = $1 AND revoked_at IS NULL
                    AND (last_used_at IS NULL OR last_used_at < now() - interval '1 minute'))
                SELECT k.project_id, k.tier, k.created_by, k.allowed_tools, k.allowed_origins, p.workspace_id,
                  p.connector_settings
                FROM project_api_keys k JOIN projects p ON p.id = k.project_id AND p.deleted_at IS NULL
                WHERE k.key_hash = $1 AND k.revoked_at IS NULL LIMIT 1";
            let Some(key) = app.db.one(QUERY, params![hex::encode(digest(&SHA256, token.as_bytes()))]).await? else {
                return deny(401, UNAUTHORIZED, "Invalid API key");
            };
            let server = key["tier"] == "server";
            if let Some(allowed) = strings(&key["allowed_origins"]).filter(|list| !list.is_empty() && !server) {
                check_origin(&allowed, &parts.headers)?;
            }
            let tools = strings(&key["allowed_tools"]);
            let tools = tools.map(|tools| tools.into_iter().map(str::to_owned).collect());
            return Self::new(&key, &key["created_by"], tools, server);
        }

        let claims = app.project_tokens.read(token).filter(|claims| claims["kind"] == "connector-proxy");
        let project = claims.as_ref().and_then(|claims| claims["projectId"].as_str()?.parse::<Uuid>().ok());
        if let Some((claims, project)) = claims.as_ref().zip(project) {
            const QUERY: &str = "
                SELECT id AS project_id, workspace_id, connector_settings FROM projects
                WHERE id = $1 AND deleted_at IS NULL";
            if let Some(found) = app.db.one(QUERY, params![project]).await? {
                return Self::new(&found, &claims["userId"], None, false);
            }
        }
        deny(401, UNAUTHORIZED, "Invalid or expired token")
    }
}

impl Caller {
    fn new(row: &Value, user: &Value, tools: Option<Vec<String>>, server: bool) -> Result<Self, Failure> {
        let id = |value: &Value| value.as_str().and_then(|text| text.parse::<Uuid>().ok());
        let (Some(project), Some(workspace)) = (id(&row["project_id"]), id(&row["workspace_id"])) else {
            return Err("a project without an id".into());
        };
        let limit = match row["connector_settings"]["rateLimitPerMinute"].as_f64() {
            Some(limit) if limit <= 0.0 => None,
            Some(limit) => Some(limit as u32),
            None => Some(if server { SERVER_CALLS } else { CALLS }),
        };
        Ok(Self { project, workspace, user: id(user), server, tools, limit })
    }

    pub fn may_use(&self, tool: &str) -> bool {
        self.tools.as_ref().is_none_or(|tools| tools.iter().any(|one| one == tool))
    }

    /// Counts a call, unless there were too many.
    pub fn has_turn(&self, app: &App) -> bool {
        let Some(limit) = self.limit else { return true };
        !matches!(app.calls.take_of(self.project.to_string(), limit, Instant::now()), Budget::Spent(_))
    }

    pub fn count(&self, app: &App) -> Result<(), Failure> {
        if self.has_turn(app) {
            return Ok(());
        }
        deny(429, "RATE_LIMITED", "Too many requests. Try again shortly.")
    }

    /// Writes down what it did. `status` is `ok`, `denied` or `error`.
    pub async fn note(&self, app: &App, what: &str, action: &str, status: &str, start: Instant) {
        self.note_error(app, what, action, status, None, start).await;
    }

    /// With the code of an error.
    pub async fn note_error(&self, app: &App, what: &str, action: &str, status: &str, error: Option<&str>, start: Instant) {
        const QUERY: &str = "
            INSERT INTO connector_audit (project_id, integration, action, user_id, status, duration_ms, error_code)
            VALUES ($1, left($2, 200), left($3, 200), $4, $5, $6::bigint::int, $7)";
        let duration = i64::try_from(start.elapsed().as_millis()).unwrap_or(0);
        let written = app.db.all(QUERY, params![self.project, what, action, self.user, status, duration, error]).await;
        if let Err(error) = written {
            tracing::warn!("cannot write down what project {} did: {error:#}", self.project);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_of_pages_are_for_their_sites() {
        let from = |name: HeaderName, value: &str| {
            let headers = HeaderMap::from_iter([(name, value.parse().unwrap())]);
            check_origin(&["https://shop.example:8080", "*.sites.example"], &headers).is_ok()
        };
        for origin in ["https://shop.example", "http://www.shop.example:3000", "https://a.sites.example"] {
            assert!(from(header::ORIGIN, origin), "{origin}");
        }
        for origin in ["https://evilshop.example", "https://shop.example.evil", "null", ""] {
            assert!(!from(header::ORIGIN, origin), "{origin}");
        }
        assert!(from(header::REFERER, "https://shop.example/a?b"));
        assert!(!from(header::REFERER, "https://evil.example/shop.example"));
    }
}
