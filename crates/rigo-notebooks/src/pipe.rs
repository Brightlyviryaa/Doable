//! The protocol over standard input and output: one JSON message per line. The
//! answers are made here or by a server that runs already.

use std::{sync::Arc, time::Duration};

use reqwest::Client;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{Mutex, Semaphore},
    task::JoinSet,
};

use crate::{limits::MAX_REQUEST, tools::App};

/// Requests worked on at once. No more are read until one is done.
const MAX_AT_ONCE: usize = 4;
const TIMEOUT: Duration = Duration::from_secs(170);
/// An answer, which may have a picture inside.
const MAX_ANSWER: usize = 8 * 1024 * 1024;

pub enum Answers {
    Own(Arc<App>),
    /// Those of a server at this address, for this person if one is set.
    Other { client: Client, url: String, user: Option<String> },
}

/// Puts this person in the arguments of a tool, also where they are one level too
/// deep.
fn act_as(message: &mut Value, user: &str) {
    if message["method"] != "tools/call" {
        return;
    }
    let Some(params) = message["params"].as_object_mut() else { return };
    let given = params.entry("arguments").or_insert_with(|| json!({}));
    if !given.is_object() {
        *given = json!({});
    }
    given["user_token"] = user.into();
    if given["inputSchema"].is_object() {
        given["inputSchema"]["user_token"] = user.into();
    }
}

impl Answers {
    /// Those of the server at `url`. When `user` is given, all is done as this
    /// person, or as nobody when it is empty: the caller cannot choose another.
    pub fn of(url: &str, user: Option<String>) -> Result<Self, reqwest::Error> {
        let client = Client::builder().no_proxy().connect_timeout(Duration::from_secs(5)).timeout(TIMEOUT).build()?;
        Ok(Self::Other { client, url: format!("{}/mcp", url.trim_end_matches('/')), user })
    }

    async fn to(&self, mut message: Value) -> Option<Value> {
        let (client, url) = match self {
            Self::Own(app) => return app.answer(&message).await,
            Self::Other { client, url, user } => {
                if let Some(user) = user {
                    act_as(&mut message, user);
                }
                (client, url)
            }
        };
        let (id, message) = (message.get("id")?, &message);
        let asked = async {
            let mut answer = client.post(url).json(message).send().await.ok()?;
            let mut body = Vec::new();
            while let Some(part) = answer.chunk().await.ok()? {
                if body.len() + part.len() > MAX_ANSWER {
                    return None;
                }
                body.extend_from_slice(&part);
            }
            serde_json::from_slice::<Value>(&body).ok().filter(|answer| answer["id"] == *id)
        };
        Some(asked.await.unwrap_or_else(|| {
            let why = "The NotebookLM server is not running, or gave no answer.";
            json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32603, "message": why } })
        }))
    }
}

/// Serves until the input ends.
pub async fn serve(
    answers: Arc<Answers>, input: impl AsyncBufRead + Unpin, output: impl AsyncWrite + Unpin + Send + 'static,
) -> std::io::Result<()> {
    let output = Arc::new(Mutex::new(output));
    let room = Arc::new(Semaphore::new(MAX_AT_ONCE));
    let mut calls = JoinSet::new();
    let mut input = input.take(0);
    loop {
        let mut line = Vec::new();
        input.set_limit(MAX_REQUEST as u64);
        input.read_until(b'\n', &mut line).await?;
        if line.is_empty() {
            break;
        }
        if line.last() != Some(&b'\n') && line.len() == MAX_REQUEST {
            return Err(std::io::Error::other("request too large"));
        }
        let Ok(message) = serde_json::from_slice::<Value>(&line) else { continue };
        let Ok(place) = room.clone().acquire_owned().await else { break };
        while calls.try_join_next().is_some() {}
        let (answers, output) = (answers.clone(), output.clone());
        calls.spawn(async move {
            let _place = place;
            let Some(answer) = answers.to(message).await else { return };
            let mut output = output.lock().await;
            // When nobody listens any more, the input ends as well.
            let _ = output.write_all(format!("{answer}\n").as_bytes()).await;
            let _ = output.flush().await;
        });
    }
    while calls.join_next().await.is_some() {}
    Ok(())
}
