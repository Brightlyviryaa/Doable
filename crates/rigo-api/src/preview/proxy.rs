//! Passes what browsers ask for in a preview on to the server of its project,
//! which starts for it, and adds to its answers what the editor needs.

use std::{sync::LazyLock, time::{Duration, Instant}};

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Path, Request, State},
    handler::Handler,
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header},
    response::{IntoResponse, Redirect, Response},
    routing::{any, get, post},
};
use futures_util::{StreamExt, stream};
use regex::Regex;
use serde_json::{Map, Value, json};
use tokio::time::{sleep, timeout};
use uuid::Uuid;

use super::{Place, State as Running, is_there, page::{self, Additions}, socket, start};
use crate::{
    Shared,
    http::{self, Answer, answer, fail},
    limits::{FAILED_PAUSE, MAX_SPOKEN, MAX_WRONG, WAKE_TIMEOUT},
    params,
    rate::Budget,
    routes::{app_ai, projects},
    zod,
};

pub fn routes() -> Router<Shared> {
    let page = any(pass);
    Router::new()
        .route("/preview/{project}/__doable/token", post(token).fallback(pass))
        .route("/preview/{project}", any(slash))
        .route("/preview/{project}/", page.clone())
        .route("/preview/{project}/{*rest}", page)
        .route("/@vite/{*rest}", any(by_page))
        .route("/@fs/{*rest}", any(by_page))
        .route("/@id/{*rest}", any(by_page))
        .route("/src/{*rest}", any(by_page))
        .route("/node_modules/{*rest}", any(by_page))
        .route("/__vite_ping", any(by_page))
        .route("/api/chat", post(app_chat).fallback(http::missing))
        .route("/visual-edit-bridge.js", get(editor))
}

/// About one connection, not the request.
const HOP: [&str; 7] =
    ["connection", "keep-alive", "proxy-connection", "te", "trailer", "transfer-encoding", "upgrade"];

pub(super) fn remove_hop(headers: &mut HeaderMap) {
    let named: Vec<String> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(',').map(|name| name.trim().to_lowercase()))
        .collect();
    for name in named.iter().map(String::as_str).chain(HOP) {
        headers.remove(name);
    }
}

async fn editor() -> impl IntoResponse {
    let headers = [
        (header::CONTENT_TYPE, "application/javascript"),
        (header::CACHE_CONTROL, "no-cache"),
        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
    ];
    (headers, page::EDITOR)
}

fn text(status: StatusCode, text: &str) -> Response {
    (status, text.to_owned()).into_response()
}

fn not_found() -> Response {
    text(StatusCode::NOT_FOUND, "Not found")
}

fn id(text: &str) -> Option<Uuid> {
    zod::is_uuid(text).then(|| text.parse().ok()).flatten()
}

fn head<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers.get(name).and_then(|value| value.to_str().ok()).unwrap_or_default()
}

/// The signed-in user, if the browser sends who that is.
fn visitor(app: &Shared, headers: &HeaderMap) -> Option<Uuid> {
    let bearer = head(headers, "authorization").strip_prefix("Bearer ").map(str::trim).filter(|token| !token.is_empty());
    let cookie = || head(headers, "cookie").split(';').find_map(|part| part.trim_start().strip_prefix("doable_access_token="));
    let given = bearer.or_else(cookie)?;
    let given = url::form_urlencoded::parse(format!("t={}", given.replace('+', "%2B")).as_bytes()).next()?.1.into_owned();
    id(&app.tokens.check(&given).ok()?.user_id)
}

/// Vite only knows the address with a slash at the end, Next.js that without.
async fn slash(state: State<Shared>, Path(project): Path<String>, request: Request) -> Response {
    let answered = pass(state, request).await;
    if answered.status() == StatusCode::NOT_FOUND && id(&project).is_some() {
        return Redirect::to(&format!("/preview/{project}/")).into_response();
    }
    answered
}

/// A token with which an app reaches the platform, for 15 minutes.
fn sign(app: &Shared, project: Uuid, workspace: &str, user: Option<Uuid>) -> Result<String, String> {
    let mut claims = Map::from_iter([
        ("projectId".to_owned(), project.to_string().into()),
        ("workspaceId".to_owned(), workspace.into()),
        ("kind".to_owned(), "connector-proxy".into()),
    ]);
    if let Some(user) = user {
        claims.insert("userId".into(), user.to_string().into());
    }
    app.project_tokens.sign(claims, 15 * 60).map_err(|error| error.to_string())
}

async fn workspace(app: &Shared, project: Uuid) -> Result<Option<String>, crate::http::Failure> {
    let row = app.db.one("SELECT workspace_id FROM projects WHERE id = $1", params![project]).await?;
    Ok(row.and_then(|row| row["workspace_id"].as_str().map(str::to_owned)))
}

/// For a preview without the editor around it. It names the user only if they
/// may open the project: everybody who has the address gets here.
async fn token(State(app): State<Shared>, Path(project): Path<String>, headers: HeaderMap) -> Answer {
    let Some(project) = id(&project) else { return fail(400, "Invalid project ID") };
    if matches!(app.previews.tokens.take(project.to_string(), Instant::now()), Budget::Spent(_)) {
        return fail(429, "Rate limited");
    }
    let Some(workspace) = workspace(&app, project).await? else { return fail(404, "Project not found") };
    let user = match visitor(&app, &headers) {
        Some(user) if projects::find(&app, &project.to_string(), user).await.is_ok() => Some(user),
        _ => None,
    };
    answer(200, json!({ "token": sign(&app, project, &workspace, user)?, "expiresIn": 15 * 60 }))
}

/// Apps made elsewhere ask an address of their own for an answer of an AI. Here
/// the AI of the platform answers, in the form that they expect.
async fn chat(app: Shared, project: Uuid, request: Request) -> Answer {
    let Some(workspace) = workspace(&app, project).await? else { return Ok(text(StatusCode::NOT_FOUND, "Project not found")) };
    let token = sign(&app, project, &workspace, visitor(&app, request.headers()))?;
    let Ok(body) = to_bytes(request.into_body(), MAX_SPOKEN).await else { return fail(413, "Payload Too Large") };
    let body: Value = serde_json::from_slice(&body).unwrap_or_default();
    let message = |message: &Value| {
        let role = message["role"].as_str().filter(|role| !role.is_empty()).unwrap_or("user");
        let parts = message["parts"].as_array().into_iter().flatten();
        let said = message["content"].as_str().map_or_else(
            || parts.filter(|part| part["type"] == "text").filter_map(|part| part["text"].as_str()).collect(),
            str::to_owned,
        );
        (!said.is_empty()).then(|| json!({ "role": role, "content": said }))
    };
    let messages: Vec<_> = body["messages"].as_array().into_iter().flatten().filter_map(message).collect();
    if messages.is_empty() {
        return Ok(text(StatusCode::BAD_REQUEST, "Empty messages"));
    }
    let asked = Request::post("/__doable/ai/chat")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::from(json!({ "messages": messages, "stream": false }).to_string()))?;
    let answered = Handler::call(app_ai::chat, asked, app).await;
    let status = answered.status();
    let body = to_bytes(answered.into_body(), MAX_SPOKEN).await.unwrap_or_default();
    if !status.is_success() {
        let why: String = String::from_utf8_lossy(&body).chars().take(500).collect();
        return Ok(text(status, &format!("Doable AI error {}: {why}", status.as_u16())));
    }
    let said = serde_json::from_slice::<Value>(&body).unwrap_or_default()["content"].take();
    let id = format!("m_{}", Uuid::new_v4().simple());
    let events = [
        json!({ "type": "start" }),
        json!({ "type": "start-step" }),
        json!({ "type": "text-start", "id": id }),
        json!({ "type": "text-delta", "id": id, "delta": said.as_str().unwrap_or_default() }),
        json!({ "type": "text-end", "id": id }),
        json!({ "type": "finish-step" }),
        json!({ "type": "finish" }),
    ];
    let events: String = events.iter().map(|event| format!("data: {event}\n\n")).collect();
    let headers = [
        ("content-type", "text/event-stream"),
        ("cache-control", "no-cache, no-transform"),
        ("x-vercel-ai-ui-message-stream", "v1"),
    ];
    Ok((headers, events + "data: [DONE]\n\n").into_response())
}

static PAGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)/preview/([0-9a-f-]{36})(?:/|$)").expect("a constant"));

/// The project in whose page a browser is.
fn of_page(headers: &HeaderMap) -> Option<Uuid> {
    let from = [head(headers, "referer"), head(headers, "origin")].into_iter().find(|from| !from.is_empty())?;
    id(PAGE.captures(from)?.get(1)?.as_str())
}

async fn app_chat(State(app): State<Shared>, request: Request) -> Answer {
    match of_page(request.headers()) {
        Some(project) => chat(app, project, request).await,
        None => {
            let why = "No preview projectId in Referer — /api/chat is only bridged when called from a Doable preview iframe";
            Ok(text(StatusCode::BAD_REQUEST, why))
        }
    }
}

fn no_store(status: StatusCode, page: String) -> Response {
    let headers = [(header::CACHE_CONTROL, "no-store"), (header::CONTENT_TYPE, "text/html; charset=UTF-8")];
    (status, headers, page).into_response()
}

/// Waits for the server, for a while.
async fn place(app: &Shared, project: Uuid) -> Option<Place> {
    if let Some(place) = app.previews.find(project) {
        return Some(place);
    }
    let failed = &app.previews.failed;
    if failed.lock().get(&project).is_some_and(|when| when.elapsed() < FAILED_PAUSE) {
        return None;
    }
    match timeout(WAKE_TIMEOUT, start(app, project, None)).await {
        Ok(Ok(_)) => app.previews.find(project),
        Ok(Err(why)) => {
            tracing::debug!("no preview of project {project}: {why}");
            let mut failed = failed.lock();
            failed.retain(|_, when| when.elapsed() < FAILED_PAUSE);
            failed.insert(project, Instant::now());
            None
        }
        Err(_) => None,
    }
}

async fn pass(State(app): State<Shared>, request: Request) -> Response {
    let path = request.uri().path().to_owned();
    let mut parts = path.splitn(4, '/').skip(2);
    let Some(project) = parts.next().and_then(id) else { return not_found() };
    let rest = parts.next().unwrap_or_default();
    if socket::is_wanted(request.headers()) {
        return socket::pass(&app.previews, project, request).await;
    }
    if request.method() == Method::POST && path.ends_with("/api/chat") {
        return chat(app, project, request).await.into_response();
    }
    let (busy, running) = {
        let mut servers = app.previews.servers.lock();
        let server = servers.get_mut(&project);
        if let Some(server) = server {
            server.used = Instant::now();
            (server.busy.clone(), *server.state.borrow() != Running::Starting)
        } else {
            (None, false)
        }
    };
    if let Some(busy) = busy.filter(|_| rest.is_empty() && request.method() == Method::GET) {
        return no_store(StatusCode::OK, page::installing(&busy));
    }
    if !running && !is_there(&app, project) {
        return not_found();
    }
    let Some(place) = place(&app, project).await else {
        let accept = head(request.headers(), "accept");
        let mut response = if accept.contains("application/json") || !accept.contains("text/html") {
            let body = json!({ "error": "dev_server_starting", "projectId": project.to_string(), "etaSeconds": WAKE_TIMEOUT.as_secs() });
            (StatusCode::SERVICE_UNAVAILABLE, axum::Json(body)).into_response()
        } else {
            no_store(StatusCode::SERVICE_UNAVAILABLE, page::WAITING.into())
        };
        response.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
        response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return response;
    };
    forward(&app, project, &place, request).await
}

/// Whether an address is of code, also when its name does not say so.
fn is_code(path: &str) -> bool {
    let kinds = [".js", ".mjs", ".cjs", ".ts", ".tsx", ".jsx"];
    let places = ["/@vite/", "/@react-refresh", "/@id/", "/@fs/", "/node_modules/"];
    kinds.iter().any(|kind| path.ends_with(kind)) || places.iter().any(|place| path.contains(place))
}

/// Whether loading the page again helps when the server could not answer: it
/// was still preparing this file.
fn is_passing(path: &str) -> bool {
    let next = ["/_next/static/", "/_next/webpack-hmr", "/_next/on-demand-entries-ping"];
    let of_app = path.split_once("/src/").is_some() && [".ts", ".tsx", ".js", ".jsx"].iter().any(|kind| path.ends_with(kind));
    path.contains(".vite/deps") || of_app || next.iter().any(|place| path.contains(place))
}

static POLICY: LazyLock<HeaderValue> = LazyLock::new(|| {
    let domain = std::env::var("DOABLE_DOMAIN").unwrap_or_else(|_| "doable.me".into());
    let rules = [
        "default-src 'self' 'unsafe-inline' 'unsafe-eval' blob: data:",
        "script-src 'self' 'unsafe-inline' 'unsafe-eval' blob: data: https://cdn.jsdelivr.net https://unpkg.com https://cdnjs.cloudflare.com https://esm.sh",
        "style-src 'self' 'unsafe-inline' https://fonts.googleapis.com https://cdn.jsdelivr.net",
        "font-src 'self' data: https://fonts.gstatic.com https://cdn.jsdelivr.net",
        "img-src * data: blob:",
        "connect-src *",
        "media-src * data: blob:",
        &format!("frame-ancestors 'self' https://{domain} https://*.{domain} http://localhost:* http://127.0.0.1:*"),
        "object-src 'none'",
    ];
    HeaderValue::from_str(&rules.join("; ")).unwrap_or(HeaderValue::from_static("object-src 'none'"))
});
const CODE: HeaderValue = HeaderValue::from_static("application/javascript; charset=utf-8");

/// Loads the page again.
const AGAIN: &str = "if (typeof window !== \"undefined\") {\n  window.location.reload();\n}\n";

type Asked = (Method, HeaderMap, Uri);

/// The request as the server gets it.
fn asked(place: &Place, request: Request) -> Result<(Asked, Body), String> {
    let (mut parts, body) = request.into_parts();
    let path = parts.uri.path_and_query().map_or("/", |path| path.as_str());
    let uri = format!("{}{path}", place.url).parse().map_err(|error| format!("{error}"))?;
    remove_hop(&mut parts.headers);
    // Its answer is changed here, so it must not be compressed.
    for name in [header::HOST, header::ACCEPT_ENCODING, header::PROXY_AUTHORIZATION] {
        parts.headers.remove(name);
    }
    Ok(((parts.method, parts.headers, uri), body))
}

async fn send(app: &Shared, (method, headers, uri): Asked, body: Body) -> Result<Response, String> {
    let mut request = Request::new(body);
    (*request.method_mut(), *request.headers_mut(), *request.uri_mut()) = (method, headers, uri);
    let answered = app.previews.client.request(request).await.map_err(|error| error.to_string())?;
    let mut answered = answered.map(Body::new);
    remove_hop(answered.headers_mut());
    Ok(answered)
}

async fn forward(app: &Shared, project: Uuid, place: &Place, request: Request) -> Response {
    let path = request.uri().path().to_owned();
    let is_code = is_code(&path);
    let (asked, body) = match asked(place, request) {
        Ok(asked) => asked,
        Err(error) => return text(StatusCode::BAD_REQUEST, &error),
    };
    let mut answered = send(app, asked.clone(), body).await;
    // Vite says 504 for a moment while it prepares a package.
    if is_code && asked.0 == Method::GET {
        for _ in 0..8 {
            if !answered.as_ref().is_ok_and(|answered| answered.status() == 504) {
                break;
            }
            sleep(Duration::from_millis(250)).await;
            answered = send(app, asked.clone(), Body::empty()).await;
        }
    }
    let mut answered = match answered {
        Ok(answered) => answered,
        Err(_) if is_passing(&path) => AGAIN.into_response(),
        Err(error) => return text(StatusCode::BAD_GATEWAY, &format!("Preview proxy error: {error}")),
    };
    let status = answered.status();
    let headers = answered.headers_mut();
    for (name, value) in [
        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        (header::ACCESS_CONTROL_ALLOW_METHODS, "GET, POST, OPTIONS"),
        (header::ACCESS_CONTROL_ALLOW_HEADERS, "*"),
        (header::CACHE_CONTROL, "no-store, no-cache, must-revalidate"),
    ] {
        headers.insert::<HeaderName>(name, HeaderValue::from_static(value));
    }
    headers.insert(header::CONTENT_SECURITY_POLICY, POLICY.clone());
    headers.remove(header::ETAG);
    headers.remove(header::LAST_MODIFIED);
    if is_code && status.is_success() {
        // Vite calls some modules pages, and browsers do not run those.
        headers.insert(header::CONTENT_TYPE, CODE);
        return answered;
    }
    if is_code && status == 500 {
        headers.insert(header::CONTENT_TYPE, CODE);
        headers.remove(header::CONTENT_LENGTH);
        let (parts, body) = answered.into_parts();
        let body = to_bytes(body, MAX_WRONG).await.unwrap_or_default();
        app.previews.miss(project, &String::from_utf8_lossy(&body));
        return Response::from_parts(parts, Body::from(body));
    }
    if matches!(status.as_u16(), 502 | 504) && is_passing(&path) {
        *answered.status_mut() = StatusCode::OK;
        answered.headers_mut().insert(header::CONTENT_TYPE, CODE);
        answered.headers_mut().remove(header::CONTENT_LENGTH);
        *answered.body_mut() = AGAIN.into();
        return answered;
    }
    let is_page = head(headers, "content-type").contains("text/html");
    if !is_page || asked.0 == Method::HEAD || matches!(status.as_u16(), 204 | 304) {
        return answered;
    }
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    headers.remove(header::CONTENT_LENGTH);
    let (parts, body) = answered.into_parts();
    let state = (body.into_data_stream(), Some(Additions::new(project)));
    let page = stream::unfold(state, |(mut body, additions)| async {
        let mut additions = additions?;
        match body.next().await {
            Some(Ok(part)) => {
                let part = additions.add(&part);
                Some((Ok(part), (body, Some(additions))))
            }
            Some(Err(error)) => Some((Err(error), (body, None))),
            None => Some((Ok(additions.end()), (body, None))),
        }
    });
    Response::from_parts(parts, Body::from_stream(page))
}

/// Some frameworks load code without the start of the address of the preview.
/// The page that asks says which project it is.
async fn by_page(State(app): State<Shared>, request: Request) -> Response {
    let Some(place) = of_page(request.headers()).and_then(|project| app.previews.find(project)) else { return not_found() };
    let answered = match asked(&place, request) {
        Ok((asked, body)) => send(&app, asked, body).await,
        Err(error) => Err(error),
    };
    let Ok(mut answered) = answered else { return text(StatusCode::BAD_GATEWAY, "Bad gateway") };
    answered.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    answered
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert!(is_code("/preview/x/src/A.tsx") && is_code("/preview/x/@vite/client") && !is_code("/preview/x/a.json"));
        assert!(is_passing("/preview/x/node_modules/.vite/deps/react.js") && !is_passing("/preview/x/a.js"));
        let of = |from: &str| of_page(&HeaderMap::from_iter([(header::REFERER, from.parse().unwrap())]));
        let project = "20000000-0000-4000-8000-000000000001";
        assert_eq!(of(&format!("https://a.b/preview/{project}/x")), project.parse().ok());
        assert_eq!(of("https://a.b/preview/20000000/x"), None);
    }
}
