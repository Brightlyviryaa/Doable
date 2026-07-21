//! Calls to the API server: chat history, and saving chat and comments.

use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::limits::{API_TIMEOUT, MAX_API_CALLS, MAX_API_RESPONSE};

#[derive(Clone)]
pub struct Api {
    client: reqwest::Client,
    base: String,
    secret: String,
    slots: Arc<Semaphore>,
}

impl Api {
    pub fn new(base: String, secret: String) -> Result<Self, reqwest::Error> {
        let client = reqwest::Client::builder()
            .timeout(API_TIMEOUT)
            // The secret header must not follow a redirect elsewhere.
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            client,
            base,
            secret,
            slots: Arc::new(Semaphore::new(MAX_API_CALLS)),
        })
    }

    /// Saves in the background. Waits for a free slot first, so a slow API
    /// slows the sender down instead of piling up tasks.
    pub async fn save(&self, path: String, body: Value) {
        let Ok(slot) = self.slots.clone().acquire_owned().await else {
            return;
        };
        let api = self.clone();
        tokio::spawn(async move {
            let _slot = slot;
            let sent = api
                .client
                .post(format!("{}{path}", api.base))
                .header("X-Internal-Secret", &api.secret)
                .json(&body)
                .send()
                .await
                .and_then(reqwest::Response::error_for_status);
            if let Err(e) = sent {
                tracing::error!("saving to {path} failed: {e}");
            }
        });
    }

    /// Fetches recent chat in the background and hands it to `then`.
    pub async fn chat_history(
        &self,
        project: uuid::Uuid,
        then: impl FnOnce(Value) + Send + 'static,
    ) {
        let Ok(slot) = self.slots.clone().acquire_owned().await else {
            return;
        };
        let api = self.clone();
        tokio::spawn(async move {
            let _slot = slot;
            match api.fetch_history(project).await {
                Some(messages) => then(json!({ "type": "chat:history", "messages": messages })),
                None => tracing::debug!(%project, "no chat history available"),
            }
        });
    }

    async fn fetch_history(&self, project: uuid::Uuid) -> Option<Vec<Value>> {
        let mut response = self
            .client
            .get(format!(
                "{}/team-chat/{project}/internal?limit=50",
                self.base
            ))
            .header("X-Internal-Secret", &self.secret)
            .send()
            .await
            .ok()?;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if body.len() + chunk.len() > MAX_API_RESPONSE {
                return None;
            }
            body.extend_from_slice(&chunk);
        }
        let mut body: Value = serde_json::from_slice(&body).ok()?;
        let rows = body.get_mut("data")?.as_array_mut()?;
        let message = |m: &mut Value| {
            let mentions = m["mentions"].take();
            json!({
                "id": m["id"].take(),
                "projectId": m["project_id"].take(),
                "userId": m["user_id"].take(),
                "displayName": m["display_name"].take(),
                "avatarUrl": null,
                "content": m["content"].take(),
                "messageType": m["message_type"].take(),
                "mentions": if mentions.is_null() { json!([]) } else { mentions },
                "parentId": m["parent_id"].take(),
                "createdAt": m["created_at"].take(),
            })
        };
        Some(
            rows.iter_mut()
                .filter(|m| m.is_object())
                .map(message)
                .collect(),
        )
    }
}
