//! One client's WebSocket, from upgrade to close.

use std::sync::Arc;
use std::time::Instant;

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use base64::prelude::{BASE64_STANDARD, Engine};
use chrono::Utc;
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::{interval, timeout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::App;
use crate::auth::Identity;
use crate::db::{self, Access};
use crate::limits::{
    CURSOR_MIN_INTERVAL, MAX_CHAT_BYTES, MAX_LABEL_BYTES, PING_INTERVAL, SILENCE_TIMEOUT,
    WRITE_TIMEOUT,
};
use crate::outbound::{self, Delivery, Outbound, OutboundQueue};
use crate::protocol::ClientMessage;
use crate::room::{Room, To, encode, timestamp, user_color};
use crate::spans::Span;

/// Upgrades first, then closes with a code: browsers hide HTTP error statuses.
pub async fn reject(mut socket: WebSocket, code: u16, reason: &'static str) {
    let frame = CloseFrame {
        code,
        reason: reason.into(),
    };
    let _ = timeout(WRITE_TIMEOUT, socket.send(Message::Close(Some(frame)))).await;
}

pub async fn run(app: Arc<App>, socket: WebSocket, identity: Identity, mut span: Span) {
    span.set("user_id", identity.user_id.as_str());
    let closed = app.shutdown.child_token();
    let (out, queue) = outbound::channel(closed.clone());
    let (sink, mut stream) = socket.split();
    let writer = tokio::spawn(write(sink, queue, closed.clone()));

    // Dropping this leaves the room, however this function ends.
    let mut client = Client {
        app,
        identity,
        out,
        room: None,
        access: Access::None,
        last_cursor: None,
    };
    // The writer stops when this is dropped, even if a message handler panics.
    let guard = closed.clone().drop_guard();

    client.reply(&json!({
        "type": "connected",
        "userId": client.identity.user_id,
        "resumeToken": "",
    }));

    loop {
        let message = tokio::select! {
            () = closed.cancelled() => break,
            message = timeout(SILENCE_TIMEOUT, stream.next()) => message,
        };
        let text = match message {
            Ok(Some(Ok(Message::Text(text)))) => text,
            Ok(Some(Ok(Message::Binary(bytes)))) => match bytes.try_into() {
                Ok(text) => text,
                Err(_) => {
                    client.error("PARSE_ERROR", "Invalid JSON");
                    continue;
                }
            },
            Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => continue,
            // Closed, broken, or silent for too long.
            Ok(Some(Ok(Message::Close(_)) | Err(_)) | None) | Err(_) => break,
        };
        match serde_json::from_str(&text) {
            Ok(message) => {
                tokio::select! {
                    () = closed.cancelled() => break,
                    () = client.handle(message, receive_span(&span, &text)) => {}
                }
            }
            Err(_) => client.error("PARSE_ERROR", "Invalid JSON"),
        }
    }
    drop(client);
    drop(guard);
    let _ = writer.await;
}

async fn write(
    mut sink: SplitSink<WebSocket, Message>,
    mut queue: OutboundQueue,
    closed: CancellationToken,
) {
    let mut ping = interval(PING_INTERVAL);
    ping.tick().await;
    loop {
        let (message, len) = tokio::select! {
            () = closed.cancelled() => break,
            next = queue.recv() => match next {
                Some(text) => { let len = text.len(); (Message::Text(text), len) }
                None => break,
            },
            _ = ping.tick() => (Message::Ping(Default::default()), 0),
        };
        let sent = timeout(WRITE_TIMEOUT, sink.send(message)).await;
        queue.sent(len);
        if !matches!(sent, Ok(Ok(()))) {
            closed.cancel();
            return;
        }
    }
    // 1001: the server is ending this connection; the client reconnects.
    let frame = CloseFrame {
        code: 1001,
        reason: "".into(),
    };
    let _ = timeout(
        std::time::Duration::from_secs(1),
        sink.send(Message::Close(Some(frame))),
    )
    .await;
}

/// Named after the message type, which the trace viewer groups by.
fn receive_span(connection: &Span, text: &str) -> Span {
    #[derive(Deserialize)]
    struct Kind {
        r#type: String,
    }
    if !connection.is_recording() {
        return Span::default();
    }
    let kind = serde_json::from_str::<Kind>(text)
        .map(|k| k.r#type)
        .unwrap_or_default();
    let kind: String = kind.chars().take(MAX_LABEL_BYTES).collect();
    let mut span = connection.child(&format!("ws.recv.{kind}"));
    span.set("ws.message.type", kind);
    span
}

struct Client {
    app: Arc<App>,
    identity: Identity,
    out: Outbound,
    room: Option<Arc<Room>>,
    /// What the user may do in `room`.
    access: Access,
    last_cursor: Option<Instant>,
}

impl Drop for Client {
    fn drop(&mut self) {
        self.leave();
    }
}

impl Client {
    fn reply(&self, message: &Value) {
        self.out.send(encode(message), Delivery::Required);
    }

    fn error(&self, code: &str, message: &str) {
        self.reply(&json!({ "type": "error", "code": code, "message": message }));
    }

    fn leave(&mut self) {
        if let Some(room) = self.room.take() {
            room.leave(&self.identity.user_id, self.out.id);
        }
    }

    async fn join(&mut self, project: Option<String>, span: &mut Span) {
        let project = project.and_then(|p| p.parse::<Uuid>().ok());
        let user = self.identity.user_id.parse::<Uuid>().ok();
        let access = match (project, user, &self.app.db) {
            (Some(project), Some(user), Some(db)) => {
                db::project_access(db, project, user)
                    .await
                    .unwrap_or_else(|e| {
                        // Never let a failed check turn into access.
                        tracing::warn!(%project, "access check failed: {e}");
                        span.fail(&e);
                        Access::None
                    })
            }
            _ => Access::None,
        };
        let allowed = access != Access::None;
        span.set("ws.room.access", if allowed { "ok" } else { "forbidden" });
        let Some(project) = project.filter(|_| allowed) else {
            span.fail("forbidden");
            self.error("FORBIDDEN_ROOM", "Not authorized to join this room");
            return;
        };
        self.leave();
        let (room, members) = self.app.rooms.join(
            project,
            self.out.clone(),
            &self.identity.user_id,
            self.identity.name.as_deref(),
        );
        self.room = Some(room);
        self.access = access;
        self.reply(&json!({ "type": "room:joined", "projectId": project, "members": members }));
        let out = self.out.clone();
        self.app
            .api
            .chat_history(project, move |history| {
                out.send(encode(&history), Delivery::Required)
            })
            .await;
    }

    async fn handle(&mut self, message: ClientMessage, mut span: Span) {
        use ClientMessage as M;
        span.set("user_id", self.identity.user_id.as_str());

        match message {
            M::RoomJoin {
                project_id,
                room_id,
            } => {
                return self.join(project_id.or(room_id), &mut span).await;
            }
            M::RoomLeave => return self.leave(),
            M::Heartbeat => {
                if let Some(room) = &self.room {
                    room.heartbeat(&self.identity.user_id);
                }
                return self.reply(&json!({ "type": "heartbeat_ack" }));
            }
            _ => {}
        }

        let Some(room) = self.room.clone() else {
            return;
        };
        span.set("project_id", room.id.to_string());
        if self.access != Access::Edit && message.needs_edit_access() {
            span.fail("read-only");
            return self.error("READ_ONLY", "You can view this project but not change it");
        }
        let me = self.identity.user_id.as_str();
        let name = self.identity.name.as_deref();
        let shown = name.unwrap_or("User");
        let tab = self.out.id;
        let others =
            |message: Value| room.broadcast(&message, To::OtherUsers(me), Delivery::Required);
        let other_tabs =
            |message: Value| room.broadcast(&message, To::OtherTabs(tab), Delivery::Required);
        let everyone = |message: Value| room.broadcast(&message, To::Everyone, Delivery::Required);

        match message {
            M::RoomJoin { .. } | M::RoomLeave | M::Heartbeat | M::Unknown => {}

            M::PresenceUpdate { data } => room.update_presence(me, tab, data),
            M::FileOpen { file_path } => room.open_file(me, tab, file_path),
            M::FileClose { file_path } => room.close_file(me, tab, &file_path),
            M::Selection { data } => room.broadcast(
                &json!({ "type": "awareness:user_selection", "userId": me, "data": data }),
                To::OtherUsers(me),
                Delivery::Latest,
            ),
            M::CursorMove {
                file_path,
                line,
                column,
            } => room.broadcast(
                &json!({
                    "type": "cursor:move", "userId": me, "displayName": shown,
                    "color": user_color(me), "filePath": file_path, "line": line, "column": column,
                }),
                To::OtherUsers(me),
                Delivery::Latest,
            ),

            M::ChatSend { data } => {
                if data.content.len() > MAX_CHAT_BYTES {
                    return self.error("MESSAGE_TOO_LARGE", "This message is too long");
                }
                let message = json!({
                    "id": Uuid::new_v4(),
                    "projectId": room.id,
                    "userId": me,
                    "displayName": name,
                    "avatarUrl": null,
                    "content": data.content,
                    "messageType": "user",
                    "mentions": data.mentions.unwrap_or_default(),
                    "parentId": data.parent_id,
                    "createdAt": timestamp(Utc::now()),
                });
                everyone(json!({ "type": "chat:message", "message": message }));
                self.app
                    .api
                    .save(format!("/team-chat/{}/internal", room.id), message)
                    .await;
            }
            M::ChatTyping { typing } => {
                others(json!({ "type": "chat:user_typing", "userId": me, "typing": typing }));
            }
            M::AiTyping { is_typing } => others(json!({
                "type": "ai:typing", "userId": me, "displayName": shown, "isTyping": is_typing,
            })),

            M::YjsSync { file_path } => {
                if let Some(path) = &file_path {
                    span.set("yjs.file_path", path.as_str());
                    if let Err(e) = room.load_file(path).await {
                        span.fail(&e);
                        tracing::warn!(project = %room.id, "loading a file failed: {e}");
                        return self
                            .error("YJS_SYNC_FAILED", "This file cannot be edited together");
                    }
                }
                let mut response = json!({
                    "type": "yjs:sync-response",
                    "data": BASE64_STANDARD.encode(room.document.encode()),
                });
                if let Some(path) = file_path {
                    response["filePath"] = path.into();
                }
                self.reply(&response);
            }
            M::YjsUpdate { data, file_path } => {
                let applied = BASE64_STANDARD
                    .decode(&data)
                    .map_err(|_| crate::document::DocError::Malformed)
                    .and_then(|bytes| room.document.apply(&bytes));
                if let Err(e) = applied {
                    span.fail(&e);
                    tracing::warn!(project = %room.id, "rejected an update: {e}");
                    return self.error("YJS_UPDATE_REJECTED", &e.to_string());
                }
                let mut update = json!({ "type": "yjs:update", "userId": me, "data": data });
                if let Some(path) = file_path {
                    update["filePath"] = path.into();
                }
                others(update);
            }

            M::VisualSelect {
                selector,
                bounding_rect,
            } => {
                if let Err(holder) = room.select_element(me, tab, &selector, &bounding_rect) {
                    self.error(
                        "VISUAL_EDIT_CONFLICT",
                        &format!("{holder} is already editing this element"),
                    );
                }
            }
            M::VisualDeselect => room.deselect_element(me, tab),
            M::VisualStyle {
                selector,
                property,
                value,
            } => other_tabs(json!({
                "type": "visual-edit:style-change", "userId": me,
                "selector": selector, "property": property, "value": value,
            })),
            M::VisualText { selector, new_text } => other_tabs(json!({
                "type": "visual-edit:text-change", "userId": me,
                "selector": selector, "newText": new_text,
            })),
            M::VisualCursor { x, y } => {
                if self
                    .last_cursor
                    .is_some_and(|at| at.elapsed() < CURSOR_MIN_INTERVAL)
                {
                    return;
                }
                room.broadcast(
                    &json!({
                        "type": "visual-edit:cursor-move", "userId": me, "displayName": shown,
                        "color": user_color(me), "x": x, "y": y,
                    }),
                    To::OtherTabs(tab),
                    Delivery::Latest,
                );
                self.last_cursor = Some(Instant::now());
            }
            M::PreviewRefresh => other_tabs(json!({ "type": "visual-edit:preview-refresh" })),

            M::CommentAdd { data } => {
                if data.content.len() > MAX_CHAT_BYTES {
                    return self.error("MESSAGE_TOO_LARGE", "This comment is too long");
                }
                let comment = json!({
                    "id": data.id,
                    "projectId": room.id,
                    "userId": me,
                    "displayName": name,
                    "userColor": user_color(me),
                    "xPercent": data.x_percent,
                    "yPercent": data.y_percent,
                    "selector": data.selector,
                    "pagePath": data.page_path,
                    "content": data.content,
                    "parentId": data.parent_id,
                    "resolved": false,
                    "createdAt": timestamp(Utc::now()),
                });
                everyone(json!({ "type": "design-comment:added", "comment": comment }));
                self.app
                    .api
                    .save(format!("/design-comments/{}/internal", room.id), comment)
                    .await;
            }
            M::CommentResolve { comment_id } => everyone(json!({
                "type": "design-comment:resolved", "commentId": comment_id, "resolvedBy": me,
            })),
            M::CommentUnresolve { comment_id } => {
                everyone(json!({ "type": "design-comment:unresolved", "commentId": comment_id }));
            }
            M::CommentDelete { comment_id } => {
                everyone(json!({ "type": "design-comment:deleted", "commentId": comment_id }));
            }
        }
    }
}
