//! What every ported route shares: who is asking, reading JSON, errors, and the
//! headers the original put on each answer.

use std::{env::var, time::Instant};

use axum::{
    body::to_bytes,
    extract::{FromRequest, FromRequestParts, Request, State, OriginalUri},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header, request::Parts, Method},
    middleware::Next,
    response::{IntoResponse, Response},
};
use rigo_common::auth::{Refused, secret_matches};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{App, Shared, db::plain, limits::MAX_BODY, params, rate, zod};

#[derive(Debug)]
pub enum Failure {
    Answer(StatusCode, Value),
    /// For the log; the client only learns that something went wrong.
    Internal(String),
}

pub type Answer = Result<Response, Failure>;

impl<E: std::fmt::Display> From<E> for Failure {
    fn from(error: E) -> Self {
        // Postgres's reason is in the source of its error.
        Self::Internal(format!("{error:#}"))
    }
}

impl Failure {
    /// In words, for the AI.
    pub fn reason(&self) -> String {
        let said = match self {
            Self::Answer(_, body) => body["message"].as_str().or(body["error"].as_str()),
            Self::Internal(error) => {
                tracing::error!("{error}");
                None
            }
        };
        said.unwrap_or("Something went wrong on the server.").to_owned()
    }
}

pub fn fail<T>(status: u16, message: &str) -> Result<T, Failure> {
    refuse(status, json!({ "error": message }))
}

pub fn refuse<T>(status: u16, body: Value) -> Result<T, Failure> {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    Err(Failure::Answer(status, body))
}

pub fn answer(status: u16, body: Value) -> Answer {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
    Ok(json_response(status, &body))
}

pub fn data(value: impl Into<Value>) -> Answer {
    answer(200, json!({ "data": value.into() }))
}

pub fn empty() -> Answer {
    Ok(StatusCode::NO_CONTENT.into_response())
}

fn json_response(status: StatusCode, body: &Value) -> Response {
    (status, [(header::CONTENT_TYPE, "application/json")], body.to_string()).into_response()
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        match self {
            Self::Answer(status, body) => json_response(status, &body),
            Self::Internal(reason) => {
                tracing::error!("{reason}");
                json_response(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "error": "Internal Server Error" }))
            }
        }
    }
}

/// The signed-in user.
pub struct User(pub Uuid);

impl FromRequestParts<Shared> for User {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &Shared) -> Result<Self, Failure> {
        let header = parts.headers.get(header::AUTHORIZATION).and_then(|value| value.to_str().ok());
        let Some(token) = header.and_then(|header| header.strip_prefix("Bearer ")) else {
            return fail(401, "Missing or invalid Authorization header");
        };
        let user = app.tokens.check(token).and_then(|user| {
            Some(user.user_id).filter(|id| zod::is_uuid(id)).and_then(|id| id.parse().ok()).ok_or(Refused::Payload)
        });
        match user {
            Ok(id) => Ok(Self(id)),
            Err(Refused::Expired) => fail(401, "Token expired"),
            Err(Refused::Payload) => fail(401, "Invalid token payload"),
            Err(Refused::Invalid) => fail(401, "Invalid token"),
        }
    }
}

/// The signed-in user, who runs the platform.
pub struct PlatformAdmin(pub Uuid);

impl FromRequestParts<Shared> for PlatformAdmin {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &Shared) -> Result<Self, Failure> {
        let User(user) = User::from_request_parts(parts, app).await?;
        const QUERY: &str = "SELECT id FROM users WHERE id = $1 AND is_platform_admin";
        match app.db.one(QUERY, params![user]).await? {
            Some(_) => Ok(Self(user)),
            None => fail(403, "Platform admin access required"),
        }
    }
}

/// Another service of ours, by the secret they share.
pub struct Internal;

impl FromRequestParts<Shared> for Internal {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &Shared) -> Result<Self, Failure> {
        let given = parts.headers.get("x-internal-secret").map(HeaderValue::as_bytes);
        if secret_matches(given, &app.internal_secret) { Ok(Self) } else { fail(403, "Forbidden") }
    }
}

/// The body, with why it could not be read.
pub struct Json<const LIMIT: usize = MAX_BODY>(Result<Value, Failure>, bool);

impl<const LIMIT: usize> FromRequest<Shared> for Json<LIMIT> {
    type Rejection = Failure;

    async fn from_request(request: Request, _: &Shared) -> Result<Self, Failure> {
        let kind = request.headers().get(header::CONTENT_TYPE).and_then(|value| value.to_str().ok());
        let declared = kind.is_some_and(is_json);
        let Ok(body) = to_bytes(request.into_body(), LIMIT).await else {
            return fail(413, "Payload Too Large");
        };
        let body = serde_json::from_slice(&body).map(plain);
        Ok(Self(body.or_else(|_| fail(400, "Invalid JSON in request body")), declared))
    }
}

fn is_json(kind: &str) -> bool {
    let kind = kind.split(';').next().unwrap_or_default().trim_end();
    let Some(kind) = kind.strip_prefix("application/") else { return false };
    kind == "json" || kind.strip_suffix("+json").is_some_and(|vendor| !vendor.is_empty())
}

impl<const LIMIT: usize> Json<LIMIT> {
    /// Without a body that can be read, an empty one.
    pub fn or_empty(self) -> Self {
        Self(self.0.or_else(|_| Ok(json!({}))), self.1)
    }

    pub fn value(self) -> Result<Value, Failure> {
        self.0
    }

    /// Checked by a route itself.
    pub fn fields(self, schema: &zod::Schema) -> Result<Value, Failure> {
        schema.parse(&self.0?).or_else(|issues| {
            refuse(400, json!({ "error": "Validation failed", "details": zod::by_field(&issues) }))
        })
    }

    /// Checked by the routes for admins of the platform.
    pub fn flat(self, schema: &zod::Schema) -> Result<Value, Failure> {
        schema.parse(&self.0?).or_else(|issues| refuse(400, json!({ "error": zod::flatten(&issues) })))
    }

    /// Checked by `zValidator`, which has answers of its own.
    pub fn validated(self, schema: &zod::Schema) -> Result<Value, Failure> {
        // It ignores a body that is not said to be JSON.
        let body = if self.1 { self.0 } else { Ok(json!({})) };
        let Ok(body) = body else { return fail(400, "Malformed JSON in request body") };
        schema.parse(&body).or_else(|issues| wrong(&issues))
    }
}

/// What `zValidator` answers.
pub fn wrong<T>(issues: &[Value]) -> Result<T, Failure> {
    refuse(400, json!({ "success": false, "error": { "issues": issues, "name": "ZodError" } }))
}

/// Which sites may read answers.
pub struct Cors {
    allowed: Vec<String>,
    /// Without a list, any port of this machine.
    local: bool,
}

impl Cors {
    pub fn from_env(production: bool) -> Self {
        Self::new(&var("CORS_ORIGINS").unwrap_or_default(), production)
    }

    pub fn new(list: &str, production: bool) -> Self {
        let allowed: Vec<_> =
            list.split(',').map(|site| site.trim().to_owned()).filter(|site| !site.is_empty()).collect();
        Self { local: allowed.is_empty() && !production, allowed }
    }

    pub fn allows(&self, origin: &str) -> bool {
        if self.allowed.iter().any(|site| site == origin) {
            return true;
        }
        let host = origin.strip_prefix("http://").or_else(|| origin.strip_prefix("https://"));
        let Some(host) = host.filter(|_| self.local) else { return false };
        let (name, port) = host.split_once(':').unwrap_or((host, "0"));
        matches!(name, "localhost" | "127.0.0.1") && !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())
    }
}

/// hono's `secureHeaders()`.
const SECURE: [(&str, &str); 11] = [
    ("cross-origin-resource-policy", "same-origin"),
    ("cross-origin-opener-policy", "same-origin"),
    ("origin-agent-cluster", "?1"),
    ("referrer-policy", "no-referrer"),
    ("strict-transport-security", "max-age=15552000; includeSubDomains"),
    ("x-content-type-options", "nosniff"),
    ("x-dns-prefetch-control", "off"),
    ("x-download-options", "noopen"),
    ("x-frame-options", "SAMEORIGIN"),
    ("x-permitted-cross-domain-policies", "none"),
    ("x-xss-protection", "0"),
];

/// Instead of those above, for what only admins see.
const ADMIN: [(&str, &str); 4] = [
    ("cache-control", "no-store, private"),
    ("pragma", "no-cache"),
    ("referrer-policy", "same-origin"),
    ("x-frame-options", "DENY"),
];

/// What websites that may ask can send.
const ALLOWED: [(&str, &str); 4] = [
    ("access-control-allow-methods", "GET,POST,PUT,PATCH,DELETE,OPTIONS"),
    (
        "access-control-allow-headers",
        "Content-Type,Authorization,x-doable-project-id,x-doable-data-api,x-doable-app-user,x-doable-surface,X-GitHub-Token",
    ),
    ("access-control-max-age", "86400"),
    ("vary", "Origin, Access-Control-Request-Headers"),
];

fn request_id() -> String {
    let mut bytes = [0; 8];
    // Only for finding a request in the log.
    let _ = getrandom::fill(&mut bytes);
    format!("req_{}", hex::encode(bytes))
}

/// For addresses and methods that there are not.
pub async fn missing(uri: OriginalUri) -> Response {
    json_response(StatusCode::NOT_FOUND, &json!({ "error": "Not Found", "path": uri.path() }))
}

/// Around every route but those of previews.
pub async fn shared(State(app): State<Shared>, request: Request, next: Next) -> Response {
    let start = Instant::now();
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let given = request.headers().get("x-request-id").cloned();
    let origin = request.headers().get(header::ORIGIN).cloned();

    let admin = path.starts_with("/admin/");
    // Published sites load a script from here, and count their visits.
    let public = path.starts_with("/analytics/");
    let picture = path.starts_with("/thumbnails/");
    // Apps play or show it.
    let made = path.starts_with("/files/integration/");
    // The website shows it in a frame, from another address.
    let framed = path.strip_prefix("/templates/").is_some_and(|path| path.trim_end_matches('/').ends_with("/preview"));
    // The pages for admins refresh themselves all the time. Signing in has limits of its own.
    let limited = !admin && !public && !picture && !path.starts_with("/auth/") && path != "/health";
    let asks = method == Method::OPTIONS;
    let budget = app.limiter.as_ref().filter(|_| limited && !asks).map(|limiter| limiter.count(request.headers(), &request, app.production));
    let mut response = match budget {
        Some(rate::Budget::Spent(_)) => {
            let body = json!({ "error": "Too many requests, please try again later." });
            json_response(StatusCode::TOO_MANY_REQUESTS, &body)
        }
        _ if asks => StatusCode::NO_CONTENT.into_response(),
        _ => next.run(request).await,
    };

    let status = response.status();
    let headers = response.headers_mut();
    if let Some(budget) = &budget {
        budget.headers(headers);
    }
    finish(&app, headers, origin.as_ref());
    if asks && headers.contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN) {
        for (name, value) in ALLOWED {
            headers.insert(HeaderName::from_static(name), HeaderValue::from_static(value));
        }
    }
    // Apps are on sites of their own, and send no cookies.
    if path.starts_with("/__doable/connector-proxy/") {
        let from = origin.unwrap_or(HeaderValue::from_static("*"));
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, from);
    }
    if public || framed || picture || made {
        for (name, _) in SECURE {
            headers.remove(name);
        }
    }
    if made {
        headers.insert("cross-origin-resource-policy", HeaderValue::from_static("cross-origin"));
    }
    if admin {
        for (name, value) in ADMIN {
            headers.insert(HeaderName::from_static(name), HeaderValue::from_static(value));
        }
    }
    let id = given.or_else(|| HeaderValue::from_str(&request_id()).ok());
    let milliseconds = start.elapsed().as_secs_f64() * 1000.0;
    let timing = format!("total;dur={milliseconds:.1};desc=\"Total Response Time\"");
    for (name, value) in [("x-request-id", id), ("server-timing", HeaderValue::from_str(&timing).ok())] {
        if let Some(value) = value {
            headers.insert(name, value);
        }
    }
    tracing::info!("{method} {path} {} {milliseconds:.0}ms", status.as_u16());
    response
}

fn finish(app: &App, headers: &mut HeaderMap, origin: Option<&HeaderValue>) {
    for (name, value) in SECURE {
        headers.insert(HeaderName::from_static(name), HeaderValue::from_static(value));
    }
    headers.insert(header::ACCESS_CONTROL_ALLOW_CREDENTIALS, HeaderValue::from_static("true"));
    headers.append(header::VARY, HeaderValue::from_static("Origin"));
    if let Some(origin) = origin.filter(|origin| origin.to_str().is_ok_and(|origin| app.cors.allows(origin))) {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins() {
        let listed = Cors::new("https://a.example, https://b.example", false);
        assert!(listed.allows("https://b.example"));
        assert!(!listed.allows("http://localhost:3000"));
        let local = Cors::new("", false);
        assert!(local.allows("http://localhost:3000") && local.allows("https://127.0.0.1"));
        assert!(!local.allows("http://localhost.evil.example") && !local.allows("http://localhost:"));
        assert!(!Cors::new("", true).allows("http://localhost:3000"));
    }

    #[test]
    fn content_types() {
        assert!(is_json("application/json") && is_json("application/json; charset=utf-8"));
        assert!(is_json("application/problem+json"));
        assert!(!is_json("text/plain") && !is_json("application/jsonp") && !is_json("application/+json"));
    }
}
