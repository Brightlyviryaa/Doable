//! Where the AI models come from: services that a user has a key for, and
//! accounts of GitHub Copilot.

use std::{
    cmp::Ordering,
    env::var,
    sync::LazyLock,
    time::{Duration, Instant},
};

use reqwest::{Client, RequestBuilder, Response, StatusCode, redirect::Policy};
use rigo_agent::{Engines, engine::Error as EngineError};
use serde_json::{Value, json};

use crate::limits::{CHECK_TIMEOUT, EMBEDDING_TIMEOUT, MAX_MODELS, MAX_MODELS_BODY};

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
        Ok(Self { client, github: github.into(), engines, passphrase })
    }

    /// The GitHub user of a token.
    pub async fn github_user(&self, token: &str) -> Result<Value, Denied> {
        let request = self.client.get(format!("{}/user", self.github)).bearer_auth(token).timeout(Duration::from_secs(10));
        let response = request.send().await.map_err(|_| Denied::GitHub(None))?;
        let status = response.status();
        if !status.is_success() {
            return Err(Denied::GitHub(Some(status.as_u16())));
        }
        let user = read(response).await.and_then(|body| serde_json::from_slice::<Value>(&body).ok());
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
            let body = read(answer).await.and_then(|body| serde_json::from_slice::<Value>(&body).ok());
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
        let url = format!("{}/embeddings", url.trim_end_matches('/'));
        let ask = |size: Option<usize>| {
            let mut body = json!({ "model": model, "input": "doable embedding self-test" });
            if let Some(size) = size {
                body["dimensions"] = size.into();
            }
            self.client.post(&url).bearer_auth(key).timeout(EMBEDDING_TIMEOUT).json(&body).send()
        };
        // As long as apps want them. Not every model can shorten its own.
        let wanted = var("DOABLE_APP_AI_DEFAULT_EMBED_DIMS").ok().and_then(|size| size.parse().ok()).unwrap_or(1536);
        let mut answer = ask(Some(wanted).filter(|size| *size > 0)).await;
        if answer.as_ref().is_ok_and(|answer| matches!(answer.status().as_u16(), 400 | 422)) {
            answer = ask(None).await;
        }
        let answer = answer.map_err(|error| {
            if error.is_timeout() { "Request timed out" } else { "Cannot reach provider: fetch failed" }.to_owned()
        })?;
        let status = answer.status();
        let body = read(answer).await.unwrap_or_default();
        if !status.is_success() {
            let text: String = String::from_utf8_lossy(&body).chars().take(200).collect();
            return Err(format!("HTTP {}: {text}", status.as_u16()));
        }
        let body: Value = serde_json::from_slice(&body).unwrap_or_default();
        let vector = body["data"][0]["embedding"].as_array().map(Vec::len);
        vector.filter(|size| *size > 0).ok_or_else(|| "Provider returned no embedding vector".into())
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

/// `None` when it is too long or stops halfway.
async fn read(mut response: Response) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len() + chunk.len() > MAX_MODELS_BODY {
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
    let body = read(response).await.and_then(|body| serde_json::from_slice(&body).ok());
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
