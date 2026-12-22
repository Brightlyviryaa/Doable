//! Where the AI models come from: services that a user has a key for, and
//! accounts of GitHub Copilot.

use std::{
    cmp::Ordering,
    collections::VecDeque,
    env::var,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

use reqwest::{Client, RequestBuilder, Response, StatusCode, redirect::Policy};
use rigo_agent::{Engines, engine::Error as EngineError};
use serde_json::{Value, json};
use tokio::{sync::Semaphore, time::timeout};

use crate::limits::{
    CHAT_SILENCE, CHAT_TIMEOUT, CHECK_TIMEOUT, EMBEDDING_TIMEOUT, MAX_APP_CHATS, MAX_EMBEDDINGS, MAX_MODELS, MAX_MODELS_BODY,
};

/// The services that are known. The website has the same file.
pub static CATALOG: LazyLock<Vec<Value>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../packages/shared/src/ai/providers.json")).expect("a list of services")
});

/// The models that a known service is offered with.
pub fn preset_models(preset: &Value) -> Vec<Value> {
    let model = |model: &Value| {
        json!({
            "id": model["id"], "name": model["name"], "contextWindow": model["contextWindow"],
            "capabilities": { "tools": model["supportsTools"], "vision": model["supportsVision"] },
        })
    };
    preset["defaultModels"].as_array().into_iter().flatten().map(model).collect()
}

pub fn preset(id: Option<&str>) -> Option<&'static Value> {
    CATALOG.iter().find(|preset| id.is_some_and(|id| preset["id"] == id))
}

pub struct Service<'a> {
    /// `openai`, `azure` or `anthropic`.
    pub kind: &'a str,
    pub url: &'a str,
    pub key: Option<&'a str>,
    pub bearer: Option<&'a str>,
    pub version: Option<&'a str>,
    pub preset: Option<&'static Value>,
}

/// What a service answered.
pub struct Check {
    pub ok: bool,
    pub latency: u64,
    /// For the user.
    pub error: Option<String>,
    pub busy: bool,
    pub models: Vec<Value>,
}

/// Why an account cannot be used.
pub enum Denied {
    /// GitHub does not know the token, or did not answer: its status, if any.
    GitHub(Option<u16>),
    NoModels,
    NotAllowed,
    /// The account may be fine.
    Unknown(EngineError),
}

pub struct Ai {
    client: Client,
    github: String,
    pub engines: Engines,
    /// Turns for apps that wait for a model.
    pub chats: Arc<Semaphore>,
    /// What Postgres encrypts keys and tokens with. Without `ENCRYPTION_KEY`,
    /// in development, Node uses another one here than for variables.
    pub passphrase: String,
}

impl Ai {
    pub fn new(github: &str, engines: Engines, passphrase: String) -> Result<Self, reqwest::Error> {
        // Only `Authorization` would be left out for another server, not the
        // headers that others want the key in.
        let policy = Policy::custom(|attempt| {
            let from = attempt.previous().last().map(|url| url.origin());
            if from == Some(attempt.url().origin()) && attempt.previous().len() < 5 {
                attempt.follow()
            } else {
                attempt.stop()
            }
        });
        let client = Client::builder().user_agent("rigo-api").redirect(policy).build()?;
        Ok(Self { client, github: github.into(), engines, chats: Arc::new(Semaphore::new(MAX_APP_CHATS)), passphrase })
    }

    /// The GitHub user of a token.
    pub async fn github_user(&self, token: &str) -> Result<Value, Denied> {
        let request = self.client.get(format!("{}/user", self.github)).bearer_auth(token).timeout(Duration::from_secs(10));
        let response = request.send().await.map_err(|_| Denied::GitHub(None))?;
        let status = response.status();
        if !status.is_success() {
            return Err(Denied::GitHub(Some(status.as_u16())));
        }
        let user = read(response, MAX_MODELS_BODY).await.and_then(|body| serde_json::from_slice::<Value>(&body).ok());
        user.filter(|user| user["login"].is_string()).ok_or(Denied::GitHub(None))
    }

    /// Whether Copilot has models for a token.
    pub async fn copilot(&self, token: &str) -> Result<(), Denied> {
        match self.engines.check_token(token).await {
            Ok(models) if models.is_empty() => Err(Denied::NoModels),
            Ok(_) => Ok(()),
            Err(error) => {
                let text = error.to_string();
                let refused = text.contains("not authorized") || text.contains("unauthorized");
                Err(if refused { Denied::NotAllowed } else { Denied::Unknown(error) })
            }
        }
    }

    /// Whether a service can be reached and knows the key, with its models.
    pub async fn check(&self, service: &Service<'_>) -> Check {
        let start = Instant::now();
        let mut answer = self.models_request(service).send().await;
        // Some have no list of models. Those that are known not to are asked
        // for the shortest answer there is.
        let first = service.preset.filter(|preset| preset["supportsModelDiscovery"] == false);
        let first = first.and_then(|preset| preset["defaultModels"][0]["id"].as_str());
        let missing = answer.as_ref().is_ok_and(|answer| answer.status() == StatusCode::NOT_FOUND);
        let mut listed = true;
        if let (true, "openai", Some(model)) = (missing, service.kind, first) {
            let url = format!("{}/chat/completions", service.url.trim_end_matches('/'));
            let body = json!({
                "model": model, "messages": [{ "role": "user", "content": "ping" }], "max_tokens": 1, "stream": false,
            });
            answer = signed(self.client.post(url), service).json(&body).send().await;
            listed = false;
        }
        let latency = start.elapsed().as_millis() as u64;
        let failed = |error, busy| Check { ok: false, latency, error: Some(error), busy, models: Vec::new() };
        let answer = match answer {
            Ok(answer) => answer,
            Err(error) if error.is_timeout() => return failed("Request timed out".into(), false),
            Err(_) => return failed("Cannot reach provider: fetch failed".into(), false),
        };
        let status = answer.status();
        if !status.is_success() {
            let body = read(answer, MAX_MODELS_BODY).await.and_then(|body| serde_json::from_slice::<Value>(&body).ok());
            let error = match body {
                Some(body) => reason(&body).unwrap_or_else(|| format!("HTTP {}", status.as_u16())),
                None => format!("HTTP {status}"),
            };
            return failed(error, status == StatusCode::TOO_MANY_REQUESTS);
        }
        let mut models = if listed { listed_models(answer).await } else { Vec::new() };
        if models.is_empty() {
            models = service.preset.map(preset_models).unwrap_or_default();
        }
        Check { ok: true, latency, error: None, busy: false, models }
    }

    /// The models of a service, or those it is known to have.
    pub async fn models(&self, service: &Service<'_>) -> Vec<Value> {
        let models = match self.models_request(service).send().await {
            Ok(answer) if answer.status().is_success() => listed_models(answer).await,
            _ => Vec::new(),
        };
        if models.is_empty() { service.preset.map(preset_models).unwrap_or_default() } else { models }
    }

    /// How long the vectors of a model for embeddings are, or why it cannot be used.
    pub async fn embedding_size(&self, url: &str, key: &str, model: &str) -> Result<usize, String> {
        let service = Service { kind: "openai", url, key: Some(key), bearer: None, version: None, preset: None };
        let body = self.embed(&service, model, &json!("doable embedding self-test")).await?;
        let vector = body["data"][0]["embedding"].as_array().map(Vec::len);
        vector.filter(|size| *size > 0).ok_or_else(|| "Provider returned no embedding vector".into())
    }

    /// The answer of a service with the vectors of a text or of several.
    pub async fn embed(&self, service: &Service<'_>, model: &str, input: &Value) -> Result<Value, String> {
        let url = format!("{}/embeddings", service.url.trim_end_matches('/'));
        let ask = |size: Option<usize>| {
            let mut body = json!({ "model": model, "input": input });
            if let Some(size) = size {
                body["dimensions"] = size.into();
            }
            signed(self.client.post(&url), service).timeout(EMBEDDING_TIMEOUT).json(&body).send()
        };
        // Not every model can shorten its own.
        let mut answer = ask(Some(vector_size()).filter(|size| *size > 0)).await;
        if answer.as_ref().is_ok_and(|answer| matches!(answer.status().as_u16(), 400 | 422)) {
            answer = ask(None).await;
        }
        let answer = answer.map_err(|error| unreachable(&error))?;
        let status = answer.status();
        let body = read(answer, MAX_EMBEDDINGS).await.unwrap_or_default();
        if !status.is_success() {
            return Err(format!("HTTP {}: {}", status.as_u16(), start_of(&body)));
        }
        Ok(serde_json::from_slice(&body).unwrap_or_default())
    }

    /// Asks a model to go on with a conversation. `messages` have a `role` and a
    /// `content`, `most` is how many tokens it may write.
    pub async fn chat(&self, service: &Service<'_>, model: &str, messages: &[Value], most: u64, live: bool) -> Result<Chat, String> {
        let url = service.url.trim_end_matches('/');
        let mut body = json!({ "model": model, "max_tokens": most, "stream": live, "messages": messages });
        let anthropic = service.kind == "anthropic";
        let mut request = if anthropic {
            let (rules, messages): (Vec<_>, Vec<_>) = messages.iter().partition(|message| message["role"] == "system");
            body["messages"] = messages.into_iter().cloned().collect();
            let rules: Vec<_> = rules.iter().filter_map(|rule| rule["content"].as_str()).collect();
            if !rules.is_empty() {
                body["system"] = rules.join("\n\n").into();
            }
            self.client.post(format!("{url}/v1/messages"))
        } else {
            self.client.post(format!("{url}/chat/completions"))
        };
        if service.kind == "azure" {
            let version = service.version.filter(|version| !version.is_empty());
            request = request.query(&version.map(|version| [("api-version", version)]));
        }
        let request = signed(request, service).timeout(CHAT_TIMEOUT).json(&body).send();
        let answer = match timeout(CHAT_SILENCE, request).await {
            Ok(answer) => answer.map_err(|error| unreachable(&error))?,
            Err(_) => return Err("Request timed out".into()),
        };
        let status = answer.status();
        if !status.is_success() {
            let body = read(answer, MAX_MODELS_BODY).await.unwrap_or_default();
            return Err(format!("Provider HTTP {}: {}", status.as_u16(), start_of(&body)));
        }
        Ok(Chat { answer: Some(answer), anthropic, live, line: Vec::new(), told: VecDeque::new(), failed: None, usage: [0; 2] })
    }

    fn models_request(&self, service: &Service) -> RequestBuilder {
        let url = service.url.trim_end_matches('/');
        let request = self.client.get(match service.kind {
            "anthropic" => format!("{url}/v1/models"),
            _ => format!("{url}/models"),
        });
        let request = if service.kind == "azure" {
            request.query(&[("api-version", service.version.filter(|version| !version.is_empty()).unwrap_or("2024-06-01"))])
        } else {
            request
        };
        signed(request, service)
    }
}

fn signed(request: RequestBuilder, service: &Service) -> RequestBuilder {
    let request = request.header("accept", "application/json").timeout(CHECK_TIMEOUT);
    let key = service.key.filter(|key| !key.is_empty());
    match service.kind {
        "anthropic" => {
            let request = request.header("anthropic-version", "2023-06-01");
            if let Some(key) = key { request.header("x-api-key", key) } else { request }
        }
        "azure" => if let Some(key) = key { request.header("api-key", key) } else { request },
        _ => match key.or(service.bearer.filter(|token| !token.is_empty())) {
            Some(token) => request.bearer_auth(token),
            None => request,
        },
    }
}

/// How long apps want vectors to be.
pub fn vector_size() -> usize {
    var("DOABLE_APP_AI_DEFAULT_EMBED_DIMS").ok().and_then(|size| size.parse().ok()).unwrap_or(1536)
}

fn unreachable(error: &reqwest::Error) -> String {
    if error.is_timeout() { "Request timed out" } else { "Cannot reach provider: fetch failed" }.to_owned()
}

fn start_of(body: &[u8]) -> String {
    String::from_utf8_lossy(body).chars().take(200).collect()
}

/// What a model says, while it does.
pub struct Chat {
    /// `None` at the end.
    answer: Option<Response>,
    anthropic: bool,
    live: bool,
    /// The one that is not complete yet.
    line: Vec<u8>,
    told: VecDeque<String>,
    /// What went wrong after that.
    failed: Option<String>,
    /// Tokens that it read and wrote, if the service says so.
    pub usage: [u64; 2],
}

impl Chat {
    /// The next part of the answer. `None` at the end.
    pub async fn next(&mut self) -> Result<Option<String>, String> {
        loop {
            if let Some(text) = self.told.pop_front() {
                return Ok(Some(text));
            }
            if let Some(why) = self.failed.take() {
                self.answer = None;
                return Err(why);
            }
            let Some(answer) = &mut self.answer else { return Ok(None) };
            let part = match timeout(CHAT_SILENCE, answer.chunk()).await {
                Ok(part) => part.map_err(|_| "The provider stopped halfway".to_owned())?,
                Err(_) => return Err("Request timed out".into()),
            };
            match part {
                Some(part) if self.live => {
                    for piece in part.split_inclusive(|byte| *byte == b'\n') {
                        self.line.extend_from_slice(piece);
                        if piece.ends_with(b"\n") {
                            self.read_line();
                        }
                    }
                }
                Some(part) => self.line.extend_from_slice(&part),
                None => {
                    self.answer = None;
                    if self.live {
                        self.read_line();
                    } else {
                        let body = serde_json::from_slice(&std::mem::take(&mut self.line)).unwrap_or_default();
                        self.read_whole(&body);
                    }
                }
            }
            if self.line.len() > MAX_MODELS_BODY {
                return Err("The provider said too much at once".into());
            }
        }
    }

    fn read_whole(&mut self, body: &Value) {
        self.count(&body["usage"]);
        if self.anthropic {
            let parts = body["content"].as_array().into_iter().flatten().filter(|part| part["type"] == "text");
            self.told.push_back(parts.filter_map(|part| part["text"].as_str()).collect());
        } else if let Some(text) = body["choices"][0]["message"]["content"].as_str() {
            self.told.push_back(text.to_owned());
        }
    }

    fn read_line(&mut self) {
        let line = std::mem::take(&mut self.line);
        let Some(line) = line.trim_ascii().strip_prefix(b"data:") else { return };
        let Ok(event) = serde_json::from_slice::<Value>(line) else { return };
        // Something can still go wrong when it has begun.
        if event["error"].is_object() {
            self.failed = Some(reason(&event).unwrap_or_else(|| "The provider failed".into()));
            return;
        }
        // Anthropic says at the start how much it read.
        self.count(&event["message"]["usage"]);
        self.count(&event["usage"]);
        let text = if self.anthropic { &event["delta"]["text"] } else { &event["choices"][0]["delta"]["content"] };
        self.told.extend(text.as_str().filter(|text| !text.is_empty()).map(str::to_owned));
    }

    fn count(&mut self, usage: &Value) {
        let names = [["prompt_tokens", "input_tokens"], ["completion_tokens", "output_tokens"]];
        for (count, names) in self.usage.iter_mut().zip(names) {
            if let Some(known) = names.iter().filter_map(|name| usage[*name].as_u64()).find(|known| *known > 0) {
                *count = known;
            }
        }
    }
}

/// `None` when it is too long or stops halfway.
async fn read(mut response: Response, most: usize) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len() + chunk.len() > most {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    Some(body)
}

fn reason(body: &Value) -> Option<String> {
    let texts = [&body["error"]["message"], &body["message"], &body["detail"]];
    let text = texts.into_iter().filter_map(Value::as_str).find(|text| !text.is_empty())?;
    Some(text.chars().take(1000).collect())
}

async fn listed_models(response: Response) -> Vec<Value> {
    let body = read(response, MAX_MODELS_BODY).await.and_then(|body| serde_json::from_slice(&body).ok());
    body.map(|body| parse_models(&body)).unwrap_or_default()
}

/// Reads `{ data: [...] }`, `{ models: [...] }` as Ollama has it, or a list.
fn parse_models(body: &Value) -> Vec<Value> {
    let list = body["data"].as_array().or(body["models"].as_array()).or(body.as_array());
    let model = |model: &Value| {
        let text = |name: &str| model[name].as_str().filter(|text| !text.is_empty());
        let (id, name) = (text("id"), text("name"));
        let mut found = json!({ "id": id.or(name)? });
        if let Some(name) = name.filter(|name| Some(*name) != id) {
            found["name"] = name.into();
        }
        let sizes = ["context_window", "context_length", "max_context_length"];
        let size = sizes.iter().filter_map(|name| model[*name].as_i64()).find(|size| *size != 0);
        if let Some(size) = size.and_then(|size| i32::try_from(size).ok()) {
            found["contextWindow"] = size.into();
        }
        Some(found)
    };
    let mut models: Vec<_> = list.into_iter().flatten().filter_map(model).take(MAX_MODELS).collect();
    models.sort_by(|a, b| compare(a["id"].as_str().unwrap_or_default(), b["id"].as_str().unwrap_or_default()));
    models
}

/// Like `localeCompare`: signs, then digits, then letters of either case.
pub fn compare(a: &str, b: &str) -> Ordering {
    const SIGNS: &str = " _-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$";
    let key = |c: char| (SIGNS.find(c).unwrap_or(SIGNS.len()), c.to_ascii_lowercase());
    let same = || b.chars().map(|c| c.is_ascii_uppercase()).cmp(a.chars().map(|c| c.is_ascii_uppercase())).reverse();
    a.chars().map(key).cmp(b.chars().map(key)).then_with(same)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn models_are_read_and_sorted() {
        let ids = |body: Value| parse_models(&body).iter().map(|model| model["id"].clone()).collect::<Vec<_>>();
        let list = json!([{ "id": "gpt-4o" }, { "id": "GPT-4.1" }, { "id": "a1" }, { "id": "A1" }, { "id": "gpt-4" }, {}]);
        assert_eq!(ids(json!({ "data": list })), ["a1", "A1", "gpt-4", "GPT-4.1", "gpt-4o"]);
        assert_eq!(ids(list), ["a1", "A1", "gpt-4", "GPT-4.1", "gpt-4o"]);
        let ollama = json!({ "models": [{ "name": "llama:8b", "context_length": 8192 }] });
        assert_eq!(parse_models(&ollama), [json!({ "id": "llama:8b", "name": "llama:8b", "contextWindow": 8192 })]);
        let named = json!([{ "id": "x", "name": "x", "context_window": 0, "max_context_length": 1e300 }]);
        assert_eq!(parse_models(&named), [json!({ "id": "x" })]);
        assert!(ids(json!({ "data": "none" })).is_empty());
    }

    #[test]
    fn known_services_have_what_is_read_from_them() {
        assert!(CATALOG.len() > 60);
        for preset in CATALOG.iter() {
            assert!(preset["id"].is_string() && preset["supportsModelDiscovery"].is_boolean(), "{preset}");
        }
        assert!(!preset_models(preset(Some("openai")).unwrap()).is_empty());
        assert!(preset(None).is_none());
    }
}
