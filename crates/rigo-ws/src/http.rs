//! HTTP routes: health, the API server's internal calls, and the upgrade.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::App;
use crate::auth::{origin_allowed, secret_matches};
use crate::connection;
use crate::document::DocError;
use crate::limits::{MAX_HTTP_BODY, MAX_WS_MESSAGE};
use crate::outbound::Delivery;
use crate::room::To;

pub fn router(app: Arc<App>) -> Router {
    let internal = Router::new()
        .route("/internal/broadcast", post(broadcast))
        .route("/internal/yjs/write", post(yjs_write))
        .route("/internal/collab-active/{project}", get(collab_active))
        .route("/internal/presence/{project}", get(presence))
        .route("/internal/stats", get(stats))
        // Runs before the body is read.
        .route_layer(middleware::from_fn_with_state(app.clone(), require_secret))
        .layer(DefaultBodyLimit::max(MAX_HTTP_BODY));
    Router::new()
        .route("/health", get(health))
        .merge(internal)
        // Proxies forward the socket under different paths.
        .fallback(upgrade)
        .method_not_allowed_fallback(|| async { (StatusCode::NOT_FOUND, "Not Found") })
        .layer(middleware::from_fn(cors))
        .with_state(app)
}

async fn cors(request: Request, next: Next) -> Response {
    let mut response = if request.method() == Method::OPTIONS {
        StatusCode::NO_CONTENT.into_response()
    } else {
        next.run(request).await
    };
    let headers = response.headers_mut();
    for (name, value) in [
        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        (header::ACCESS_CONTROL_ALLOW_METHODS, "GET, POST, OPTIONS"),
        (
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            "Content-Type, X-Internal-Secret",
        ),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

async fn require_secret(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    let given = request
        .headers()
        .get("x-internal-secret")
        .map(HeaderValue::as_bytes);
    if secret_matches(given, &app.internal_secret) {
        next.run(request).await
    } else {
        (StatusCode::FORBIDDEN, "Forbidden").into_response()
    }
}

async fn health(State(app): State<Arc<App>>) -> Json<Value> {
    let rooms = app.rooms.all();
    let users: usize = rooms.iter().map(|r| r.user_count()).sum();
    Json(json!({ "status": "ok", "rooms": rooms.len(), "users": users }))
}

/// Everything that could grow, for monitoring and for the leak test.
async fn stats(State(app): State<Arc<App>>) -> Json<Value> {
    let rooms = app.rooms.all();
    Json(json!({
        "connections": app.max_connections - app.slots.available_permits(),
        "rooms": rooms.len(),
        "users": rooms.iter().map(|r| r.user_count()).sum::<usize>(),
        "files": rooms.iter().map(|r| r.document.loaded_files()).sum::<usize>(),
        "queuedBytes": rooms.iter().map(|r| r.queued_bytes()).sum::<usize>(),
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Broadcast {
    project_id: String,
    message: Value,
    exclude_user_id: Option<String>,
}

async fn broadcast(State(app): State<Arc<App>>, body: Bytes) -> Response {
    let Ok(body) = serde_json::from_slice::<Broadcast>(&body) else {
        return (StatusCode::BAD_REQUEST, "Invalid JSON").into_response();
    };
    let mut span = app.tracer.root("ws.internal.broadcast");
    span.set("project_id", body.project_id.as_str());
    span.set("ws.broadcast.type", body.message["type"].clone());
    if let Some(room) = body
        .project_id
        .parse()
        .ok()
        .and_then(|id| app.rooms.get(id))
    {
        let to = body
            .exclude_user_id
            .as_deref()
            .map_or(To::Everyone, To::OtherUsers);
        room.broadcast(&body.message, to, Delivery::Required);
    }
    "ok".into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct YjsWrite {
    project_id: String,
    file_path: String,
    content: Option<String>,
    operation: String,
    old_string: Option<String>,
    new_string: Option<String>,
    #[serde(default)]
    replace_all: bool,
}

async fn yjs_write(State(app): State<Arc<App>>, body: Bytes) -> Response {
    let Ok(body) = serde_json::from_slice::<YjsWrite>(&body) else {
        return (StatusCode::BAD_REQUEST, "Invalid JSON").into_response();
    };
    // Tells the API to write the file itself.
    let not_handled = || Json(json!({ "handled": false })).into_response();
    let room = body
        .project_id
        .parse()
        .ok()
        .and_then(|id| app.rooms.get(id));
    let Some(room) = room.filter(|r| r.user_count() > 0) else {
        return not_handled();
    };
    let path = &body.file_path;
    let result = match (
        body.operation.as_str(),
        &body.content,
        &body.old_string,
        &body.new_string,
    ) {
        ("write", Some(content), ..) => room
            .write_file(path, content)
            .await
            .map(|()| json!({ "handled": true })),
        ("edit", _, Some(old), Some(new)) if !old.is_empty() => {
            room.edit_file(path, old, new, body.replace_all).await.map(
                |r| json!({ "handled": true, "success": r.success, "occurrences": r.occurrences }),
            )
        }
        _ => return (StatusCode::BAD_REQUEST, "Invalid operation").into_response(),
    };
    match result {
        Ok(result) => Json(result).into_response(),
        Err(DocError::Full | DocError::TooManyFiles) => not_handled(),
        Err(e) => {
            tracing::error!(project = %room.id, "collaborative write failed: {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, "Internal error").into_response()
        }
    }
}

async fn collab_active(State(app): State<Arc<App>>, Path(project): Path<String>) -> Json<Value> {
    let users = project
        .parse::<Uuid>()
        .ok()
        .and_then(|id| app.rooms.get(id))
        .map_or(0, |room| room.user_count());
    Json(json!({ "active": users > 0, "users": users }))
}

async fn presence(State(app): State<Arc<App>>, Path(project): Path<String>) -> Json<Value> {
    let users = project
        .parse::<Uuid>()
        .ok()
        .and_then(|id| app.rooms.get(id))
        .map_or_else(Vec::new, |room| room.presence());
    Json(json!({ "users": users }))
}

#[derive(Deserialize)]
struct Credentials {
    token: Option<String>,
}

async fn upgrade(
    State(app): State<Arc<App>>,
    Query(credentials): Query<Credentials>,
    headers: HeaderMap,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    let Ok(upgrade) = upgrade else {
        return (StatusCode::NOT_FOUND, "Not Found").into_response();
    };
    let origin = headers
        .get(header::ORIGIN)
        .map(|o| o.to_str().unwrap_or("invalid"));
    if !origin_allowed(origin, &app.allowed_origins, app.production) {
        tracing::warn!("rejected a WebSocket from origin {origin:?}");
        return (StatusCode::FORBIDDEN, "Forbidden origin").into_response();
    }
    let Ok(slot) = app.slots.clone().try_acquire_owned() else {
        return (StatusCode::SERVICE_UNAVAILABLE, "Too many connections").into_response();
    };
    let identity = credentials
        .token
        .as_deref()
        .map(|token| app.tokens.verify(token));
    let span = app.tracer.root("ws.connection");
    upgrade
        .max_message_size(MAX_WS_MESSAGE)
        .max_frame_size(MAX_WS_MESSAGE)
        .on_upgrade(move |socket| async move {
            let _slot = slot;
            match identity {
                None => connection::reject(socket, 4001, "Missing token").await,
                Some(None) => connection::reject(socket, 4002, "Invalid token").await,
                Some(Some(identity)) => connection::run(app, socket, identity, span).await,
            }
        })
}
