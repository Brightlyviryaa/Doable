//! A project's connected users, their presence, and its shared document.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use axum::extract::ws::Utf8Bytes;
use base64::prelude::{BASE64_STANDARD, Engine};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::document::{DocError, Document, EditResult};
use crate::limits::{
    DISCONNECT_AFTER, IDLE_AFTER, MAX_LABEL_BYTES, MAX_OPEN_FILES, MAX_PATH_BYTES,
};
use crate::outbound::{Delivery, Outbound};
use crate::protocol::PresenceUpdate;
use crate::storage::Storage;

pub const SERVER_AUTHOR: &str = "__ai__";

const COLORS: [&str; 16] = [
    "#E57373", "#F06292", "#BA68C8", "#9575CD", "#7986CB", "#64B5F6", "#4FC3F7", "#4DD0E1",
    "#4DB6AC", "#81C784", "#AED581", "#FFD54F", "#FFB74D", "#FF8A65", "#A1887F", "#90A4AE",
];

/// Must match the web client, which derives the same colour locally.
pub fn user_color(user_id: &str) -> &'static str {
    let hash = user_id.encode_utf16().fold(0i32, |h, unit| {
        h.wrapping_mul(31).wrapping_add(i32::from(unit))
    });
    COLORS[hash.unsigned_abs() as usize % COLORS.len()]
}

pub fn timestamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub fn encode(message: &Value) -> Utf8Bytes {
    message.to_string().into()
}

/// Who receives a broadcast.
#[derive(Clone, Copy)]
pub enum To<'a> {
    Everyone,
    /// Everyone but this user, in any tab.
    OtherUsers(&'a str),
    /// Everyone but this tab.
    OtherTabs(u64),
}

struct Connection {
    out: Outbound,
    status: String,
    current_file: Option<String>,
    current_view: String,
    joined_at: DateTime<Utc>,
    last_active: DateTime<Utc>,
    active: Instant,
    open_files: Vec<String>,
    selector: Option<String>,
}

impl Connection {
    fn touch(&mut self) {
        self.last_active = Utc::now();
        self.active = Instant::now();
    }
}

struct User {
    id: String,
    name: Option<String>,
    /// Never empty: the user goes when the last connection does.
    connections: Vec<Connection>,
}

impl User {
    fn presence(&self, c: &Connection) -> Value {
        json!({
            "userId": self.id,
            "displayName": self.name,
            "avatarUrl": null,
            "status": c.status,
            "currentFile": c.current_file,
            "currentView": c.current_view,
            "joinedAt": timestamp(c.joined_at),
            "lastActiveAt": timestamp(c.last_active),
            "color": user_color(&self.id),
        })
    }

    fn most_active(&self) -> Option<&Connection> {
        self.connections.iter().max_by_key(|c| c.active)
    }
}

struct Members {
    users: Vec<User>,
    empty_since: Option<Instant>,
}

impl Members {
    fn broadcast(&self, message: &Value, to: To<'_>, delivery: Delivery) {
        let data = encode(message);
        for user in &self.users {
            if matches!(to, To::OtherUsers(id) if id == user.id) {
                continue;
            }
            for c in &user.connections {
                if !matches!(to, To::OtherTabs(id) if id == c.out.id) {
                    c.out.send(data.clone(), delivery);
                }
            }
        }
    }

    fn user(&mut self, id: &str) -> Option<&mut User> {
        self.users.iter_mut().find(|u| u.id == id)
    }

    fn presence(&self) -> Vec<Value> {
        self.users
            .iter()
            .filter_map(|u| u.most_active().map(|c| u.presence(c)))
            .collect()
    }

    fn broadcast_open_files(&self) {
        let mut data = Map::new();
        for user in &self.users {
            let mut files: Vec<&str> = Vec::new();
            for file in user.connections.iter().flat_map(|c| &c.open_files) {
                if !files.contains(&file.as_str()) {
                    files.push(file);
                }
            }
            if !files.is_empty() {
                data.insert(user.id.clone(), json!(files));
            }
        }
        self.broadcast(
            &json!({ "type": "awareness:files_open", "data": data }),
            To::Everyone,
            Delivery::Required,
        );
    }
}

pub struct Room {
    pub id: Uuid,
    pub document: Document,
    members: Mutex<Members>,
}

impl Room {
    pub fn new(id: Uuid, storage: Storage) -> Self {
        Self {
            id,
            document: Document::new(storage),
            members: Mutex::new(Members {
                users: Vec::new(),
                empty_since: Some(Instant::now()),
            }),
        }
    }

    fn members(&self) -> MutexGuard<'_, Members> {
        self.members.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn join(&self, out: Outbound, user_id: &str, name: Option<&str>) -> Vec<Value> {
        let mut members = self.members();
        members.empty_since = None;
        let now = Utc::now();
        let connection = Connection {
            out,
            status: "active".into(),
            current_file: None,
            current_view: "code".into(),
            joined_at: now,
            last_active: now,
            active: Instant::now(),
            open_files: Vec::new(),
            selector: None,
        };
        if let Some(user) = members.user(user_id) {
            user.connections.push(connection);
        } else {
            let user = User {
                id: user_id.to_owned(),
                name: name.map(str::to_owned),
                connections: vec![connection],
            };
            let joined = json!({
                "type": "presence:user_joined",
                "user": user.presence(&user.connections[0]),
            });
            members.users.push(user);
            members.broadcast(&joined, To::OtherUsers(user_id), Delivery::Required);
        }
        members.presence()
    }

    pub fn leave(&self, user_id: &str, connection: u64) {
        let mut members = self.members();
        let Some(index) = members.users.iter().position(|u| u.id == user_id) else {
            return;
        };
        let connections = &mut members.users[index].connections;
        connections.retain(|c| c.out.id != connection);
        if !connections.is_empty() {
            return;
        }
        members.users.remove(index);
        for kind in ["presence:user_left", "visual-edit:deselect"] {
            members.broadcast(
                &json!({ "type": kind, "userId": user_id }),
                To::Everyone,
                Delivery::Required,
            );
        }
        if members.users.is_empty() {
            members.empty_since = Some(Instant::now());
        }
    }

    pub fn broadcast(&self, message: &Value, to: To<'_>, delivery: Delivery) {
        self.members().broadcast(message, to, delivery);
    }

    pub fn update_presence(&self, user_id: &str, connection: u64, update: PresenceUpdate) {
        let fits = |s: &String| !s.is_empty() && s.len() <= MAX_LABEL_BYTES;
        self.with_connection(user_id, connection, |c| {
            if let Some(file) = update.current_file {
                c.current_file = file.filter(|f| f.len() <= MAX_PATH_BYTES);
            }
            if let Some(view) = update.current_view.filter(fits) {
                c.current_view = view;
            }
            if let Some(status) = update.status.filter(fits) {
                c.status = status;
            }
            c.touch();
        });
        let mut members = self.members();
        let Some(user) = members.user(user_id) else {
            return;
        };
        let Some(c) = user.connections.iter().find(|c| c.out.id == connection) else {
            return;
        };
        let message = json!({ "type": "presence:user_updated", "user": user.presence(c) });
        members.broadcast(&message, To::OtherUsers(user_id), Delivery::Required);
    }

    fn with_connection(&self, user_id: &str, connection: u64, f: impl FnOnce(&mut Connection)) {
        let mut members = self.members();
        if let Some(c) = members
            .user(user_id)
            .and_then(|u| u.connections.iter_mut().find(|c| c.out.id == connection))
        {
            f(c);
        }
    }

    pub fn open_file(&self, user_id: &str, connection: u64, path: String) {
        if path.len() > MAX_PATH_BYTES {
            return;
        }
        self.with_connection(user_id, connection, |c| {
            if !c.open_files.contains(&path) {
                if c.open_files.len() >= MAX_OPEN_FILES {
                    c.open_files.remove(0);
                }
                c.open_files.push(path.clone());
            }
            c.current_file = Some(path);
            c.touch();
        });
        self.members().broadcast_open_files();
    }

    pub fn close_file(&self, user_id: &str, connection: u64, path: &str) {
        self.with_connection(user_id, connection, |c| {
            c.open_files.retain(|f| f != path);
            if c.current_file.as_deref() == Some(path) {
                c.current_file = None;
            }
        });
        self.members().broadcast_open_files();
    }

    /// Fails with the name of whoever is already editing that element.
    pub fn select_element(
        &self,
        user_id: &str,
        connection: u64,
        selector: &str,
        bounding_rect: &Value,
    ) -> Result<(), String> {
        let mut members = self.members();
        let holder = members.users.iter().find(|u| {
            u.id != user_id
                && u.connections
                    .iter()
                    .any(|c| c.selector.as_deref() == Some(selector))
        });
        if let Some(holder) = holder {
            return Err(holder.name.clone().unwrap_or_else(|| "User".into()));
        }
        let Some(user) = members.user(user_id) else {
            return Ok(());
        };
        for c in &mut user.connections {
            c.selector = Some(selector.to_owned());
        }
        let message = json!({
            "type": "visual-edit:select",
            "userId": user_id,
            "displayName": user.name.as_deref().unwrap_or("User"),
            "color": user_color(user_id),
            "selector": selector,
            "boundingRect": bounding_rect,
        });
        members.broadcast(&message, To::OtherTabs(connection), Delivery::Required);
        Ok(())
    }

    pub fn deselect_element(&self, user_id: &str, connection: u64) {
        let mut members = self.members();
        if let Some(user) = members.user(user_id) {
            for c in &mut user.connections {
                c.selector = None;
            }
        }
        members.broadcast(
            &json!({ "type": "visual-edit:deselect", "userId": user_id }),
            To::OtherTabs(connection),
            Delivery::Required,
        );
    }

    pub fn heartbeat(&self, user_id: &str) {
        let mut members = self.members();
        let Some(user) = members.user(user_id) else {
            return;
        };
        for c in &mut user.connections {
            c.touch();
            if c.status == "idle" {
                c.status = "active".into();
            }
        }
        let message =
            json!({ "type": "presence:user_updated", "user": user.presence(&user.connections[0]) });
        members.broadcast(&message, To::Everyone, Delivery::Required);
    }

    /// Marks quiet users idle and disconnects those who stopped sending
    /// heartbeats. Their connection tasks then remove them from the room.
    pub fn check_idle(&self) {
        let mut members = self.members();
        let mut idle = Vec::new();
        for user in &mut members.users {
            let Some(latest) = user.most_active() else {
                continue;
            };
            let quiet = latest.active.elapsed();
            let was_active = latest.status == "active";
            if quiet > DISCONNECT_AFTER {
                user.connections.iter().for_each(|c| c.out.close());
            } else if quiet > IDLE_AFTER && was_active {
                user.connections
                    .iter_mut()
                    .for_each(|c| c.status = "idle".into());
                if let Some(latest) = user.most_active() {
                    idle.push(
                        json!({ "type": "presence:user_updated", "user": user.presence(latest) }),
                    );
                }
            }
        }
        for message in idle {
            members.broadcast(&message, To::Everyone, Delivery::Required);
        }
    }

    pub fn presence(&self) -> Vec<Value> {
        self.members().presence()
    }

    pub fn user_count(&self) -> usize {
        self.members().users.len()
    }

    pub fn empty_since(&self) -> Option<Instant> {
        self.members().empty_since
    }

    /// Bytes waiting in this room's send queues. Broadcasts share one buffer,
    /// so real memory use is at most this.
    pub fn queued_bytes(&self) -> usize {
        let members = self.members();
        members
            .users
            .iter()
            .flat_map(|u| &u.connections)
            .map(|c| c.out.queued_bytes())
            .sum()
    }

    // ─── Document ────────────────────────────────────────

    fn broadcast_update(&self, update: &[u8]) {
        self.broadcast(
            &json!({
                "type": "yjs:update",
                "userId": SERVER_AUTHOR,
                "data": BASE64_STANDARD.encode(update),
            }),
            To::Everyone,
            Delivery::Required,
        );
    }

    /// Later edits build on the loaded text, so everyone gets it, not just
    /// whoever opened the file.
    pub async fn load_file(&self, path: &str) -> Result<(), DocError> {
        if let Some(update) = self.document.load(path).await? {
            self.broadcast_update(&update);
        }
        Ok(())
    }

    pub async fn write_file(&self, path: &str, content: &str) -> Result<(), DocError> {
        self.load_file(path).await?;
        let update = self.document.write(path, content)?;
        self.broadcast_update(&update);
        Ok(())
    }

    pub async fn edit_file(
        &self,
        path: &str,
        old: &str,
        new: &str,
        all: bool,
    ) -> Result<EditResult, DocError> {
        self.load_file(path).await?;
        let (result, update) = self.document.edit(path, old, new, all)?;
        if let Some(update) = update {
            self.broadcast_update(&update);
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_match_the_web_client() {
        // Produced by userColor() in the original TypeScript.
        assert_eq!(user_color(""), COLORS[0]);
        assert_eq!(user_color("a"), COLORS[97 % 16]);
        assert_eq!(user_color("ab"), COLORS[(97 * 31 + 98) % 16]);
    }

    #[test]
    fn silent_users_become_idle_and_are_then_disconnected() {
        use crate::outbound::channel;
        use tokio_util::sync::CancellationToken;
        let room = Room::new(Uuid::new_v4(), Storage::new("unused".into()));
        let closed = CancellationToken::new();
        let (out, _queue) = channel(closed.clone());
        room.join(out.clone(), "u", None);
        let quiet_for = |by| {
            let at = Instant::now().checked_sub(by).unwrap();
            room.with_connection("u", out.id, |c| c.active = at);
            room.check_idle();
            room.presence()[0]["status"].clone()
        };
        assert_eq!(quiet_for(IDLE_AFTER / 2), "active");
        assert_eq!(quiet_for(IDLE_AFTER * 2), "idle");
        assert!(!closed.is_cancelled());
        room.heartbeat("u");
        assert_eq!(room.presence()[0]["status"], "active");
        quiet_for(DISCONNECT_AFTER * 2);
        assert!(closed.is_cancelled());
    }

    #[test]
    fn open_files_are_capped() {
        use crate::outbound::channel;
        use tokio_util::sync::CancellationToken;
        let room = Room::new(Uuid::new_v4(), Storage::new("unused".into()));
        let (out, _queue) = channel(CancellationToken::new());
        room.join(out.clone(), "u", None);
        for i in 0..MAX_OPEN_FILES * 3 {
            room.open_file("u", out.id, format!("f{i}"));
        }
        room.with_connection("u", out.id, |c| {
            assert_eq!(c.open_files.len(), MAX_OPEN_FILES)
        });
    }
}
