//! What is offered over HTTP: the tools at `/mcp`, and a place for the extension
//! of the browser to bring cookies.

use std::{collections::HashMap, convert::Infallible, sync::Arc};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{Next, from_fn_with_state},
    response::{Html, IntoResponse, Response, Sse, sse::Event},
    routing::{get, post},
};
use futures_util::stream;
use reqwest::Url;
use serde_json::{Value, json};
use tokio::sync::{Semaphore, broadcast::error::RecvError};

use crate::{
    limits::{KEEP_ALIVE, MAX_LISTENERS, MAX_REQUEST, MAX_TOKEN},
    tools::App,
};

pub struct Door {
    app: Arc<App>,
    listeners: Arc<Semaphore>,
    /// Only programs on this machine come in, and who uses the public address.
    is_local: bool,
}

type Shared = State<Arc<Door>>;

pub fn router(app: Arc<App>, is_local: bool) -> Router {
    let door = Arc::new(Door { app, listeners: Arc::new(Semaphore::new(MAX_LISTENERS)), is_local });
    Router::new()
        .route("/", get(about))
        .route("/health", get(|| async { Json(json!({ "status": "ok", "name": "rigo-notebooks" })) }))
        // Answers are not streamed, so there is nothing to listen to.
        .route("/mcp", post(mcp))
        .route("/sync-cookies", post(sync))
        .route("/auth-events", get(events))
        .route("/register", get(register))
        .route("/register.html", get(|| async { Html(include_str!("../assets/register.html")) }))
        .route("/infographic-image/{job}", get(picture))
        .layer(DefaultBodyLimit::max(MAX_REQUEST))
        .layer(from_fn_with_state(door.clone(), guard))
        .with_state(door)
}

fn is_this_machine(host: &str) -> bool {
    let name = host.rsplit_once(':').map_or(host, |(name, port)| if port.ends_with(']') { host } else { name });
    matches!(name, "localhost" | "127.0.0.1" | "[::1]")
}

/// Keeps pages of other sites away, which could use this server through a
/// browser on this machine.
async fn guard(State(door): Shared, request: Request, next: Next) -> Response {
    let public = Url::parse(&door.app.public).map(|url| url.origin().ascii_serialization()).unwrap_or_default();
    let public_host = public.split_once("://").map_or("", |(_, host)| host);
    let (host, origin) = {
        let text = |name| request.headers().get(name).and_then(|value: &HeaderValue| value.to_str().ok()).map(str::to_owned);
        // HTTP/2 has it in the address.
        let host = text(header::HOST).or_else(|| Some(request.uri().authority()?.to_string()));
        (host.unwrap_or_default(), text(header::ORIGIN))
    };
    if door.is_local && !is_this_machine(&host) && host != public_host {
        return (StatusCode::FORBIDDEN, "Unknown host. Set NOTEBOOKLM_PUBLIC_URL to the address of this server.").into_response();
    }
    let Some(origin) = origin else { return next.run(request).await };
    let is_extension = ["chrome-extension://", "moz-extension://"].iter().any(|start| origin.starts_with(start));
    let is_same = origin == public || origin.split_once("://").is_some_and(|(_, name)| name == host);
    if !is_extension && !is_same {
        return (StatusCode::FORBIDDEN, "Other sites may not use this server").into_response();
    }
    let mut answer = if request.method() == Method::OPTIONS {
        StatusCode::NO_CONTENT.into_response()
    } else {
        next.run(request).await
    };
    let headers = answer.headers_mut();
    if let Ok(origin) = HeaderValue::from_str(&origin) {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    }
    headers.insert(header::VARY, HeaderValue::from_static("origin"));
    headers.insert(header::ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static("GET, POST"));
    headers.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, HeaderValue::from_static("content-type, accept, authorization"));
    answer
}

async fn about() -> Json<Value> {
    Json(json!({
        "name": "NotebookLM MCP Server", "version": env!("CARGO_PKG_VERSION"),
        "endpoints": { "mcp": "POST /mcp", "register": "GET /register.html", "health": "GET /health" },
    }))
}

async fn mcp(State(door): Shared, body: Bytes) -> Response {
    let wrong = |why| (StatusCode::BAD_REQUEST, Json(json!({
        "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": why },
    })));
    match serde_json::from_slice::<Value>(&body) {
        Ok(message) if message.is_object() => match door.app.answer(&message).await {
            Some(answer) => Json(answer).into_response(),
            None => StatusCode::ACCEPTED.into_response(),
        },
        Ok(_) => wrong("One message at a time").into_response(),
        Err(_) => wrong("Parse error").into_response(),
    }
}

async fn sync(State(door): Shared, headers: HeaderMap, body: Bytes) -> Response {
    let wrong = |status, why: &str| (status, Json(json!({ "success": false, "error": why }))).into_response();
    let body: Value = serde_json::from_slice(&body).unwrap_or_default();
    let Some(cookies) = body["cookies"].as_array() else { return wrong(StatusCode::BAD_REQUEST, "Invalid cookies format") };
    let token = body["user_token"].as_str().unwrap_or_default().trim();
    if token.len() > MAX_TOKEN {
        return wrong(StatusCode::BAD_REQUEST, "Invalid user token");
    }
    let agent = headers.get(header::USER_AGENT).and_then(|agent| agent.to_str().ok()).map(str::to_owned);
    match door.app.people.bring(token, cookies, agent) {
        Ok(taken) => {
            tracing::info!("{taken} of {} cookies were taken", cookies.len());
            let mode = if token.is_empty() { "legacy" } else { "per-user" };
            let user = Some(token).filter(|token| !token.is_empty());
            Json(json!({ "success": true, "count": cookies.len(), "user_token": user, "mode": mode })).into_response()
        }
        Err(why) => wrong(StatusCode::SERVICE_UNAVAILABLE, &why),
    }
}

/// Tells the extension of someone when they have to sign in again.
async fn events(State(door): Shared, Query(query): Query<HashMap<String, String>>) -> Response {
    let token = query.get("user_token").map_or("", |token| token.trim()).to_owned();
    let busy = || (StatusCode::SERVICE_UNAVAILABLE, "too many listeners").into_response();
    if token.len() > MAX_TOKEN {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Ok(place) = door.listeners.clone().try_acquire_owned() else { return busy() };
    let Some(person) = door.app.people.meet(&token) else { return busy() };
    let name = if token.is_empty() { "__legacy__".to_owned() } else { token };
    let event = move |kind: &str| Event::default().data(json!({ "type": kind, "user_token": name }).to_string());
    let heard = person.listen();
    let events = stream::unfold((heard, person, place, event, true), |(mut heard, person, place, event, first)| async move {
        if first {
            let connected = event("connected");
            return Some((Ok::<_, Infallible>(connected), (heard, person, place, event, false)));
        }
        match heard.recv().await {
            Ok(()) | Err(RecvError::Lagged(_)) => Some((Ok(event("reauth")), (heard, person, place, event, false))),
            Err(RecvError::Closed) => None,
        }
    });
    let alive = axum::response::sse::KeepAlive::new().interval(KEEP_ALIVE).text("keepalive");
    Sse::new(events).keep_alive(alive).into_response()
}

async fn register() -> Response {
    let mut bytes = [0; 16];
    if getrandom::fill(&mut bytes).is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    Json(json!({
        "success": true, "user_token": format!("user_{}", hex::encode(bytes)),
        "instructions": "Copy this token into your Chrome extension settings, then sync your cookies.",
    }))
    .into_response()
}

/// Whoever has the address may see it.
async fn picture(State(door): Shared, Path(job): Path<String>) -> Response {
    let Some(picture) = door.app.jobs.picture(&job).await else {
        return (StatusCode::NOT_FOUND, "Infographic image not found (job unknown, still processing, or expired).").into_response();
    };
    let headers = [(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, "public, max-age=86400, immutable")];
    (headers, picture).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_this_machine() {
        for host in ["localhost", "localhost:3001", "127.0.0.1:3001", "[::1]", "[::1]:3001"] {
            assert!(is_this_machine(host), "{host}");
        }
        for host in ["", "evil.com:3001", "localhost.evil.com", "127.0.0.1.evil.com:80"] {
            assert!(!is_this_machine(host), "{host}");
        }
    }
}
