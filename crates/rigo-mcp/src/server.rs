//! The Model Context Protocol over standard input and output: one JSON
//! message per line.

use std::sync::Arc;

use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{Mutex, Semaphore},
    task::JoinSet,
};

use crate::{
    limits::{MAX_CALLS, MAX_REQUEST},
    ui,
};

const VERSIONS: [&str; 5] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05", "2024-10-07"];

/// What a tool returns; an error is told to the AI as text.
pub type Outcome = Result<Vec<Value>, String>;

pub trait App: Send + Sync + 'static {
    const NAME: &'static str;
    /// The tools as JSON, the way `tools/list` returns them.
    const TOOLS: &'static str;

    /// `None` when there is no such tool.
    fn call(&self, tool: &str, args: &Value) -> impl Future<Output = Option<Outcome>> + Send;
}

/// Serves until the input ends.
pub async fn serve<A: App>(
    app: Arc<A>,
    input: impl AsyncBufRead + Unpin,
    output: impl AsyncWrite + Unpin + Send + 'static,
) -> std::io::Result<()> {
    let output = Arc::new(Mutex::new(output));
    let room = Arc::new(Semaphore::new(MAX_CALLS));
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
        // Notifications and answers need no reply.
        let (Some(id), Some(method)) = (message.get("id"), message["method"].as_str()) else {
            continue;
        };
        let (id, method) = (id.clone(), method.to_owned());
        let Ok(permit) = room.clone().acquire_owned().await else { break };
        while calls.try_join_next().is_some() {}
        let (app, output) = (app.clone(), output.clone());
        calls.spawn(async move {
            let _permit = permit;
            let mut reply = match answer(&*app, &method, &message["params"]).await {
                Ok(result) => json!({ "result": result, "jsonrpc": "2.0", "id": id }),
                Err((code, text)) => {
                    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": text } })
                }
            }
            .to_string();
            reply.push('\n');
            let mut output = output.lock().await;
            // When nobody listens any more, the input ends as well.
            let _ = output.write_all(reply.as_bytes()).await;
            let _ = output.flush().await;
        });
    }
    while calls.join_next().await.is_some() {}
    Ok(())
}

async fn answer<A: App>(app: &A, method: &str, params: &Value) -> Result<Value, (i32, &'static str)> {
    match method {
        "initialize" => {
            let asked = params["protocolVersion"].as_str().unwrap_or_default();
            let version = if VERSIONS.contains(&asked) { asked } else { VERSIONS[0] };
            Ok(json!({
                "protocolVersion": version,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": A::NAME, "version": "0.1.0" },
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => {
            let tools: Value = serde_json::from_str(A::TOOLS).map_err(|_| (-32603, "Internal error"))?;
            Ok(json!({ "tools": tools }))
        }
        "tools/call" => {
            let name = params["name"].as_str().ok_or((-32602, "Invalid params: name is required"))?;
            let outcome = app.call(name, &params["arguments"]).await;
            Ok(match outcome.unwrap_or_else(|| Err(format!("Unknown tool: {name}"))) {
                Ok(content) => json!({ "content": content }),
                Err(error) => json!({ "content": [ui::text(error)], "isError": true }),
            })
        }
        _ => Err((-32601, "Method not found")),
    }
}

/// The start of a prompt: its name and the quoted options that are set.
pub fn headline(name: &str, options: &[(&str, &Value)]) -> String {
    let mut line = name.to_owned();
    for (option, value) in options {
        if crate::js::truthy(value) {
            let value = crate::js::string(value).replace('"', "\\\"");
            line += &format!(" {option}=\"{value}\"");
        }
    }
    line
}

/// The answer of every `create_...` tool: a card that sends the prompt, and a
/// note telling the AI to wait for it.
pub fn build_card(server: &str, card: String, note: &str) -> Outcome {
    let uri = format!("ui://{server}/auto-build/{}", ui::now());
    Ok(vec![ui::resource(uri, card), ui::text(note)])
}
