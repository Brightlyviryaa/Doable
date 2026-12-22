//! Tells the people in a project's room, through the WebSocket server.

use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::limits::{BROADCAST_TIMEOUT, MAX_BROADCASTS};

pub struct Live {
    client: reqwest::Client,
    url: String,
    secret: String,
    slots: Arc<Semaphore>,
}

impl Live {
    pub fn new(server: &str, secret: &str) -> Result<Self, reqwest::Error> {
        Ok(Self {
            client: reqwest::Client::builder().no_proxy().timeout(BROADCAST_TIMEOUT).build()?,
            url: format!("{server}/internal/broadcast"),
            secret: secret.into(),
            slots: Arc::new(Semaphore::new(MAX_BROADCASTS)),
        })
    }

    /// Does not wait: the message is already saved.
    pub fn tell(&self, project: &str, message: Value) {
        let Ok(slot) = self.slots.clone().try_acquire_owned() else {
            tracing::warn!("the WebSocket server is too slow; dropped a message");
            return;
        };
        let body = json!({ "projectId": project, "message": message });
        let request = self.client.post(&self.url).header("x-internal-secret", &self.secret).json(&body);
        tokio::spawn(async move {
            let sent = request.send().await.and_then(reqwest::Response::error_for_status);
            if let Err(error) = sent {
                tracing::warn!("the WebSocket server did not take a message: {error}");
            }
            drop(slot);
        });
    }
}
