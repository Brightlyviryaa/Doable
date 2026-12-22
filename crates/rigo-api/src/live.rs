//! Tells the people in a project's room, through the WebSocket server.

use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::{Semaphore, mpsc};

use crate::limits::{BROADCAST_TIMEOUT, MAX_BROADCASTS, MAX_ROOM_MESSAGE, MAX_ROOM_WAITING};

pub struct Live {
    client: reqwest::Client,
    server: String,
    secret: String,
    slots: Arc<Semaphore>,
}

impl Live {
    pub fn new(server: &str, secret: &str) -> Result<Self, reqwest::Error> {
        Ok(Self {
            client: reqwest::Client::builder().no_proxy().timeout(BROADCAST_TIMEOUT).build()?,
            server: server.into(),
            secret: secret.into(),
            slots: Arc::new(Semaphore::new(MAX_BROADCASTS)),
        })
    }

    fn post(&self, path: &str, body: &Value) -> reqwest::RequestBuilder {
        self.client.post(format!("{}{path}", self.server)).header("x-internal-secret", &self.secret).json(body)
    }

    /// Shows a file that was written to those who have it open.
    pub async fn write(&self, project: &str, name: &str, content: &str) {
        let body = json!({ "projectId": project, "filePath": name, "content": content, "operation": "write" });
        let sent = self.post("/internal/yjs/write", &body).send().await.and_then(reqwest::Response::error_for_status);
        if let Err(error) = sent {
            tracing::warn!("the WebSocket server did not take a file: {error}");
        }
    }

    /// Does not wait: the message is already saved.
    pub fn tell(&self, project: &str, message: Value) {
        let Ok(slot) = self.slots.clone().try_acquire_owned() else {
            tracing::warn!("the WebSocket server is too slow; dropped a message");
            return;
        };
        let body = json!({ "projectId": project, "message": message });
        let request = self.post("/internal/broadcast", &body);
        tokio::spawn(async move {
            let sent = request.send().await.and_then(reqwest::Response::error_for_status);
            if let Err(error) = sent {
                tracing::warn!("the WebSocket server did not take a message: {error}");
            }
            drop(slot);
        });
    }

    /// Tells everyone in a project but one user, in this order, for as long as the
    /// room is kept.
    pub fn room(&self, project: &str, except: &str) -> Room {
        let (sender, mut waiting) = mpsc::channel::<Value>(MAX_ROOM_WAITING);
        let request = self.post("/internal/broadcast", &Value::Null);
        let (project, except) = (project.to_owned(), except.to_owned());
        tokio::spawn(async move {
            let mut failed = false;
            while let Some(mut message) = waiting.recv().await {
                // Pieces of a text that came in the meantime go with it.
                let mut other = None;
                while message["type"] == "ai:stream-chunk" && message["chunk"].as_str().map_or(0, str::len) < 8192 {
                    let Ok(next) = waiting.try_recv() else { break };
                    let same = ["type", "isThinking"].iter().all(|name| next[*name] == message[*name]);
                    if !same {
                        other = Some(next);
                        break;
                    }
                    if let (Value::String(all), Some(more)) = (&mut message["chunk"], next["chunk"].as_str()) {
                        all.push_str(more);
                    }
                }
                for message in [Some(message), other].into_iter().flatten() {
                    let body = json!({ "projectId": project, "message": message, "excludeUserId": except });
                    let Some(request) = request.try_clone() else { return };
                    let sent = request.json(&body).send().await.and_then(reqwest::Response::error_for_status);
                    if let Err(error) = &sent
                        && !failed
                    {
                        tracing::warn!("the WebSocket server did not take a message: {error}");
                    }
                    failed = sent.is_err();
                }
            }
        });
        Room(sender)
    }
}

pub struct Room(mpsc::Sender<Value>);

impl Room {
    /// Does not wait. What is too much is left out: the end has the whole text.
    pub fn say(&self, message: Value) {
        if message.to_string().len() <= MAX_ROOM_MESSAGE {
            let _ = self.0.try_send(message);
        }
    }
}
