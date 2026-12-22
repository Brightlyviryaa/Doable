//! Google's service refuses some of what the runtime sends to services like
//! OpenAI's. This stands between them, on this machine only: it leaves that out,
//! and tries again when the service is busy.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::any,
};
use parking_lot::Mutex;
use reqwest::Client;
use rigo_agent::Provider;
use serde_json::{Map, Value, json};
use tokio::{net::TcpListener, time::sleep};
use url::Url;

use crate::limits::{CONNECT_TIMEOUT, MAX_TURNS};

const HOST: &str = "generativelanguage.googleapis.com";
const TRIES: u32 = 12;
const MAX_WAIT: Duration = Duration::from_secs(60);
/// A conversation with its pictures.
const MAX_BODY: usize = 64 * 1024 * 1024;

/// Why a turn has to wait.
#[derive(Clone)]
pub struct Busy {
    pub error: String,
    pub status: u16,
    /// In milliseconds since 1970.
    pub next: u64,
    pub attempt: u32,
}

impl Busy {
    pub const TRIES: u32 = TRIES;
}

struct Between {
    client: Client,
    service: String,
    waiting: Mutex<HashMap<String, Busy>>,
}

#[derive(Clone)]
pub struct Gemini {
    port: u16,
    between: Arc<Between>,
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64)
}

impl Gemini {
    /// Runs as long as this program. `service` is where Google answers.
    pub async fn start(service: &str) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let client = Client::builder().connect_timeout(CONNECT_TIMEOUT).build()?;
        let between = Arc::new(Between { client, service: service.into(), waiting: Mutex::default() });
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        let router = Router::new()
            .route("/{turn}/{*path}", any(pass))
            .layer(DefaultBodyLimit::max(MAX_BODY))
            .with_state(between.clone());
        tokio::spawn(axum::serve(listener, router).into_future());
        Ok(Self { port, between })
    }

    /// Has a provider reach Google through here, if it is Google's.
    pub fn lead(&self, provider: Provider, turn: &str) -> Provider {
        match Url::parse(&provider.base_url) {
            Ok(url) if url.host_str() == Some(HOST) => {
                Provider { base_url: format!("http://127.0.0.1:{}/{turn}{}", self.port, url.path()), ..provider }
            }
            _ => provider,
        }
    }

    pub fn busy(&self, turn: &str) -> Option<Busy> {
        self.between.waiting.lock().get(turn).filter(|busy| busy.next + 5000 > now()).cloned()
    }

    pub fn forget(&self, turn: &str) {
        self.between.waiting.lock().remove(turn);
    }
}

/// Leaves out what is `null`, or says it as a text.
fn without_nulls(value: Value) -> Value {
    match value {
        Value::Null => "".into(),
        Value::Array(items) => items.into_iter().map(without_nulls).collect(),
        Value::Object(fields) => {
            let kept = fields.into_iter().filter(|(name, value)| {
                !value.is_null() || !matches!(&**name, "function_call" | "tool_calls" | "tool_choice" | "name" | "description")
            });
            Value::Object(kept.map(|(name, value)| (name, without_nulls(value))).collect())
        }
        other => other,
    }
}

fn message(message: &mut Map<String, Value>) {
    if message.get("content").is_none_or(Value::is_null) {
        message.insert("content".into(), "".into());
    }
    for call in message.get_mut("tool_calls").and_then(Value::as_array_mut).into_iter().flatten() {
        if call["function"].is_object() && call["function"]["arguments"].is_null() {
            call["function"]["arguments"] = "{}".into();
        }
    }
}

fn accepted(mut body: Value) -> Value {
    const REFUSED: [&str; 13] = [
        "parallel_tool_calls", "frequency_penalty", "presence_penalty", "logprobs", "top_logprobs", "logit_bias", "user",
        "service_tier", "store", "metadata", "stream_options", "thinking", "prompt_cache_key",
    ];
    if let Value::Object(fields) = &mut body {
        for name in REFUSED {
            fields.shift_remove(name);
        }
        for one in fields.get_mut("messages").and_then(Value::as_array_mut).into_iter().flatten() {
            if let Value::Object(one) = one {
                message(one);
            }
        }
    }
    without_nulls(body)
}

fn wrong(status: StatusCode, message: String, kind: &str, code: Option<&str>) -> Response {
    let mut error = json!({ "message": message, "type": kind });
    if let Some(code) = code {
        error["code"] = code.into();
    }
    (status, axum::Json(json!({ "error": error }))).into_response()
}

async fn pass(
    State(between): State<Arc<Between>>,
    Path((turn, path)): Path<(String, String)>,
    method: Method,
    headers: HeaderMap,
    request: Request,
) -> Response {
    let query = request.uri().query().map(|query| format!("?{query}")).unwrap_or_default();
    let url = format!("{}/{path}{query}", between.service);
    let Ok(body) = axum::body::to_bytes(request.into_body(), MAX_BODY).await else {
        return wrong(StatusCode::PAYLOAD_TOO_LARGE, "The conversation is too large".into(), "proxy_error", None);
    };
    let body = match serde_json::from_slice(&body) {
        Ok(json) if method == Method::POST => Bytes::from(accepted(json).to_string()),
        _ => body,
    };
    let mut last = String::new();
    for attempt in 1..=TRIES {
        let mut request = between.client.request(method.clone(), &url);
        for name in ["authorization", "x-goog-api-key"] {
            if let Some(value) = headers.get(name) {
                request = request.header(name, value);
            }
        }
        if method == Method::POST {
            request = request.header(header::CONTENT_TYPE, "application/json").body(body.clone());
        }
        let usual = Duration::from_secs(2_u64.pow(attempt).min(20));
        let (status, error, wait) = match request.send().await {
            Ok(answer) if matches!(answer.status().as_u16(), 429 | 503) => {
                let said = answer.headers().get(header::RETRY_AFTER).and_then(|after| after.to_str().ok()?.parse().ok());
                let status = answer.status().as_u16();
                let wait = said.map_or(usual, Duration::from_secs).min(MAX_WAIT);
                (status, answer.text().await.unwrap_or_default(), wait)
            }
            Ok(answer) => {
                between.waiting.lock().remove(&turn);
                let kind = answer.headers().get(header::CONTENT_TYPE).cloned();
                let mut response = Response::new(Body::empty());
                *response.status_mut() = answer.status();
                if let Some(kind) = kind {
                    response.headers_mut().insert(header::CONTENT_TYPE, kind);
                }
                *response.body_mut() = Body::new(reqwest::Body::from(answer));
                return response;
            }
            Err(error) => (0, error.without_url().to_string(), usual),
        };
        last = error.chars().take(500).collect();
        if attempt == TRIES {
            between.waiting.lock().remove(&turn);
            if status == 0 {
                return wrong(StatusCode::BAD_GATEWAY, format!("Proxy error: {last}"), "proxy_error", None);
            }
            break;
        }
        {
            let mut waiting = between.waiting.lock();
            if waiting.len() > MAX_TURNS * 2 {
                waiting.clear();
            }
            let next = now() + wait.as_millis() as u64;
            waiting.insert(turn.clone(), Busy { error: last.clone(), status, next, attempt });
        }
        sleep(wait).await;
    }
    let message =
        format!("Rate limit exceeded on AI provider (Gemini). Retried for over 2 minutes. Provider response: {last}");
    // With 429, the runtime would try as often again.
    wrong(StatusCode::BAD_REQUEST, message, "rate_limit_exceeded", Some("rate_limit"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_google_refuses_is_left_out() {
        let sent = json!({
            "model": "g", "parallel_tool_calls": true, "tool_choice": null, "stop": null,
            "messages": [
                { "role": "assistant", "name": null, "tool_calls": [{ "id": "1", "function": { "name": "a", "arguments": null } }] },
                { "role": "tool", "content": null, "tool_call_id": null },
            ],
            "tools": [{ "function": { "name": "a", "description": null } }],
        });
        assert_eq!(accepted(sent), json!({
            "model": "g", "stop": "",
            "messages": [
                { "role": "assistant", "tool_calls": [{ "id": "1", "function": { "name": "a", "arguments": "{}" } }], "content": "" },
                { "role": "tool", "content": "", "tool_call_id": "" },
            ],
            "tools": [{ "function": { "name": "a" } }],
        }));
    }

    #[tokio::test]
    async fn it_waits_for_a_busy_service() {
        let asked = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = asked.clone();
        let service = Router::new().fallback(move |headers: HeaderMap, request: Request| {
            let seen = seen.clone();
            async move {
                let key = headers["authorization"].to_str().unwrap().to_owned();
                seen.lock().push(format!("{} {key}", request.uri()));
                if seen.lock().len() == 1 {
                    return (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "1")], "slow down").into_response();
                }
                "data: hi\n\n".into_response()
            }
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(axum::serve(listener, service).into_future());

        let gemini = Gemini::start(&address).await.unwrap();
        let provider = |url: &str| Provider {
            kind: None, wire_api: None, base_url: url.into(), api_key: None, bearer_token: None, azure: None,
        };
        assert_eq!(gemini.lead(provider("https://api.openai.com/v1"), "t").base_url, "https://api.openai.com/v1");
        let led = gemini.lead(provider(&format!("https://{HOST}/v1beta/openai/")), "t").base_url;
        let request = Client::builder().no_proxy().build().unwrap().post(format!("{led}chat/completions"));
        let answer = tokio::spawn(request.header("authorization", "Bearer k").body("{}").send());
        sleep(Duration::from_millis(500)).await;
        let busy = gemini.busy("t").unwrap();
        assert_eq!((busy.status, busy.attempt, &*busy.error), (429, 1, "slow down"));
        assert_eq!(answer.await.unwrap().unwrap().text().await.unwrap(), "data: hi\n\n");
        assert!(gemini.busy("t").is_none());
        assert_eq!(*asked.lock(), ["/v1beta/openai/chat/completions Bearer k"; 2]);
    }
}
