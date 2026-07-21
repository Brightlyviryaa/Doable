//! A stand-in for a model service: it speaks the OpenAI protocol and does what
//! the message tells it to.
//!
//! - `call <tool> <json>` calls the tool, then answers `done`.
//! - `hang` starts to answer and never ends.
//! - `flood <n>` answers with n pieces of 1 kB.
//! - `fail` answers with an error.
//! - anything else is answered with `you said: ...`.

#![allow(dead_code, reason = "each test file uses its own part")]

use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use parking_lot::Mutex;
use rigo_agent::{
    Engine, EngineConfig, Event, Policy, PolicyStore, Provider, Sandbox, SessionConfig, Turn,
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};

pub struct FakeModel {
    url: String,
    seen: Arc<Seen>,
    task: tokio::task::JoinHandle<()>,
}

#[derive(Default)]
struct Seen {
    last: Mutex<Value>,
    hung_up: AtomicUsize,
}

impl Drop for FakeModel {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl FakeModel {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let seen = Arc::new(Seen::default());
        let shared = seen.clone();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let seen = shared.clone();
                tokio::spawn(async move {
                    let _ = answer(stream, seen).await;
                });
            }
        });
        Self { url, seen, task }
    }

    /// The last request the runtime made.
    pub fn last_request(&self) -> Value {
        self.seen.last.lock().clone()
    }

    /// The tools the AI was offered in the last request.
    pub fn tools(&self) -> Vec<String> {
        let request = self.last_request();
        let tools = request["tools"].as_array().into_iter().flatten();
        let mut names: Vec<String> =
            tools.map(|tool| tool["function"]["name"].as_str().unwrap().into()).collect();
        names.sort();
        names
    }

    /// Waits until the runtime has hung up on `count` answers.
    pub async fn hung_up(&self, count: usize) {
        within(10, async {
            while self.seen.hung_up.load(Ordering::Relaxed) < count {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
    }

    pub fn config(&self) -> SessionConfig {
        let provider = json!({ "type": "openai", "wireApi": "completions", "baseUrl": self.url, "apiKey": "test" });
        SessionConfig {
            model: Some("vendor/Test-1.5".into()),
            provider: Some(serde_json::from_value::<Provider>(provider).unwrap()),
            ..SessionConfig::default()
        }
    }
}

async fn answer(stream: TcpStream, seen: Arc<Seen>) -> std::io::Result<()> {
    let mut stream = BufReader::new(stream);
    let mut line = String::new();
    stream.read_line(&mut line).await?;
    let chat = line.starts_with("POST") && line.contains("/chat/completions");
    let mut length = 0;
    loop {
        line.clear();
        stream.read_line(&mut line).await?;
        let header = line.trim().to_lowercase();
        if header.is_empty() {
            break;
        }
        if let Some(value) = header.strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    stream.read_exact(&mut body).await?;
    if !chat {
        return stream.write_all(b"HTTP/1.1 404 Not Found\r\nconnection: close\r\ncontent-length: 0\r\n\r\n").await;
    }
    let request: Value = serde_json::from_slice(&body)?;
    let messages = request["messages"].as_array().unwrap().clone();
    *seen.last.lock() = request;
    let last = messages.last().unwrap();
    let text = match &last["content"] {
        Value::String(text) => text.clone(),
        parts => parts.as_array().into_iter().flatten().filter_map(|part| part["text"].as_str()).collect(),
    };
    // The runtime wraps the message in context of its own.
    let find = |word: &str| {
        let lines = text.lines().map(|line| line.trim().trim_start_matches("[[PLAN]] "));
        lines.filter_map(|line| line.strip_prefix(word)).next().map(str::to_owned)
    };
    if last["role"] == "user" && find("fail").is_some() {
        return stream
            .write_all(b"HTTP/1.1 400 Bad Request\r\nconnection: close\r\ncontent-length: 34\r\n\r\n{\"error\":{\"message\":\"no credit\"}}\n")
            .await;
    }
    stream
        .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n")
        .await?;
    if last["role"] == "tool" {
        send(&mut stream, json!({ "content": "done" })).await?;
    } else if let Some((tool, args)) = find("call ").as_deref().and_then(|call| call.split_once(' ')) {
        let call = json!([{ "index": 0, "id": format!("call_{}", messages.len()), "type": "function",
            "function": { "name": tool, "arguments": args } }]);
        send(&mut stream, json!({ "tool_calls": call })).await?;
        return finish(&mut stream, "tool_calls").await;
    } else if find("hang").is_some() {
        send(&mut stream, json!({ "content": "wait" })).await?;
        // Ends when the runtime hangs up.
        let _ = stream.read_u8().await;
        seen.hung_up.fetch_add(1, Ordering::Relaxed);
        return Ok(());
    } else if let Some(count) = find("flood ") {
        for _ in 0..count.trim().parse().unwrap() {
            send(&mut stream, json!({ "content": "x".repeat(1024) })).await?;
        }
    } else {
        for piece in ["you said: ", text.trim()] {
            send(&mut stream, json!({ "content": piece })).await?;
        }
    }
    finish(&mut stream, "stop").await
}

async fn send(stream: &mut BufReader<TcpStream>, delta: Value) -> std::io::Result<()> {
    chunk(stream, json!([{ "index": 0, "delta": delta, "finish_reason": null }])).await
}

async fn finish(stream: &mut BufReader<TcpStream>, reason: &str) -> std::io::Result<()> {
    chunk(stream, json!([{ "index": 0, "delta": {}, "finish_reason": reason }])).await?;
    stream.write_all(b"data: [DONE]\n\n").await?;
    stream.shutdown().await
}

async fn chunk(stream: &mut BufReader<TcpStream>, choices: Value) -> std::io::Result<()> {
    let chunk = json!({ "id": "c1", "object": "chat.completion.chunk", "created": 1, "model": "m",
        "choices": choices });
    stream.write_all(format!("data: {chunk}\n\n").as_bytes()).await
}

/// A directory that is removed at the end.
pub struct Dir(pub PathBuf);

impl Dir {
    pub fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rigo-agent-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("project")).unwrap();
        std::fs::create_dir_all(dir.join("state")).unwrap();
        Self(dir.canonicalize().unwrap())
    }

    pub fn path(&self, path: &str) -> String {
        self.0.join(path).to_str().unwrap().into()
    }

    pub fn project(&self) -> PathBuf {
        self.0.join("project")
    }

    pub fn config(&self) -> EngineConfig {
        EngineConfig {
            program: None,
            server: None,
            model: None,
            github_token: None,
            state_dir: self.0.join("state"),
        }
    }

    pub async fn engine(&self) -> Engine {
        Engine::start(self.config()).await.unwrap()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub async fn within<T>(seconds: u64, work: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(seconds), work).await.expect("took too long")
}

pub fn sandbox(project: &Path, policy: Policy) -> Arc<Sandbox> {
    let policies = Arc::new(PolicyStore::new(policy).unwrap());
    Arc::new(Sandbox::new("u1", project, policies, None))
}

/// Reads a turn to its end.
pub async fn read(mut turn: Turn) -> Vec<Arc<Event>> {
    let mut events = Vec::new();
    while let Some(event) = within(30, turn.next()).await {
        events.push(event);
    }
    events
}

/// Reads until the AI has started to answer.
pub async fn read_start(turn: &mut Turn) {
    while within(30, turn.next()).await.expect("ended").kind != "assistant.message_delta" {}
}

pub fn find<'a>(events: &'a [Arc<Event>], kind: &str) -> &'a Event {
    let event = events.iter().find(|event| event.kind == kind);
    event.unwrap_or_else(|| panic!("no {kind}"))
}

pub fn is_running(process: u32) -> bool {
    let state = Command::new("ps").args(["-o", "stat=", "-p", &process.to_string()]).output().unwrap();
    let state = String::from_utf8(state.stdout).unwrap();
    !state.trim().is_empty() && !state.starts_with('Z')
}

pub async fn gone(process: u32) {
    within(10, async {
        while is_running(process) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
}
