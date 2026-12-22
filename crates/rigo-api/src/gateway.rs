//! Asks Node for what is not ported yet. Nobody else can ask it.

use std::time::Duration;

use axum::{
    body::{Body, BodyDataStream, to_bytes},
    extract::Request,
    http::{HeaderMap, header},
};
use futures_util::StreamExt;
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::{TokioExecutor, TokioTimer},
};
use serde_json::Value;
use tokio::{net::TcpStream, time::timeout};

use crate::limits::{ACTION_TIMEOUT, CONNECT_TIMEOUT, MAX_ACTION_ANSWER, NODE_IDLE, NODE_IDLE_CONNECTIONS};

pub struct Gateway {
    client: Client<HttpConnector, Body>,
    /// Host and port of Node.
    node: String,
}

/// About one connection, not the request.
const HOP: [&str; 7] =
    ["connection", "keep-alive", "proxy-connection", "te", "trailer", "transfer-encoding", "upgrade"];

pub(crate) fn remove_hop(headers: &mut HeaderMap) {
    let named: Vec<String> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(',').map(|name| name.trim().to_lowercase()))
        .collect();
    for name in named.iter().map(String::as_str).chain(HOP) {
        headers.remove(name);
    }
}

impl Gateway {
    pub fn new(node: String) -> Self {
        let mut connector = HttpConnector::new();
        connector.set_connect_timeout(Some(CONNECT_TIMEOUT));
        connector.set_nodelay(true);
        let client = Client::builder(TokioExecutor::new())
            .pool_timer(TokioTimer::new())
            .pool_idle_timeout(NODE_IDLE)
            .pool_max_idle_per_host(NODE_IDLE_CONNECTIONS)
            .build(connector);
        Self { client, node }
    }

    pub async fn is_up(&self) -> bool {
        matches!(timeout(CONNECT_TIMEOUT, TcpStream::connect(&self.node)).await, Ok(Ok(_)))
    }

    /// Has Node do something that takes a while: it tells what happens, one value
    /// per line.
    pub async fn listen(&self, path: &str, secret: &str, body: &Value) -> Result<Lines, String> {
        let response = self.send(path, secret, body).await?;
        if !response.status().is_success() {
            return Err(format!("the Node API answered {}", response.status()));
        }
        Ok(Lines { parts: Body::new(response.into_body()).into_data_stream(), rest: Vec::new(), seen: 0 })
    }

    async fn send(&self, path: &str, secret: &str, body: &Value) -> Result<hyper::Response<hyper::body::Incoming>, String> {
        let request = Request::post(format!("http://{}{path}", self.node))
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-internal-secret", secret)
            .body(Body::from(body.to_string()))
            .map_err(|error| error.to_string())?;
        self.client.request(request).await.map_err(|error| {
            tracing::warn!("no answer from the Node API: {error:?}");
            "The API is starting or not reachable. Try again in a moment.".to_owned()
        })
    }

    /// Has Node do something that only it can, or says why it could not.
    pub async fn ask(&self, path: &str, secret: &str, body: &Value) -> Result<Value, String> {
        self.ask_for(path, secret, body, ACTION_TIMEOUT).await
    }

    pub async fn ask_for(&self, path: &str, secret: &str, body: &Value, limit: Duration) -> Result<Value, String> {
        let work = async {
            let response = self.send(path, secret, body).await?;
            let status = response.status();
            let bytes = to_bytes(Body::new(response.into_body()), MAX_ACTION_ANSWER).await;
            let bytes = bytes.map_err(|_| "The answer is too large".to_owned())?;
            let answer: Value = serde_json::from_slice(&bytes).map_err(|_| format!("the Node API answered {status}"))?;
            if status.is_success() {
                return Ok(answer);
            }
            Err(answer["error"].as_str().unwrap_or("Unknown error").to_owned())
        };
        timeout(limit, work).await.map_err(|_| "It took too long".to_owned())?
    }
}

pub struct Lines {
    parts: BodyDataStream,
    /// What came after the last line.
    rest: Vec<u8>,
    /// How much of it has no end of a line.
    seen: usize,
}

impl Lines {
    pub async fn next(&mut self) -> Result<Option<Value>, String> {
        loop {
            if let Some(end) = self.rest[self.seen..].iter().position(|byte| *byte == b'\n') {
                let line: Vec<_> = self.rest.drain(..=self.seen + end).collect();
                self.seen = 0;
                return serde_json::from_slice(&line).map(Some).map_err(|error| error.to_string());
            }
            self.seen = self.rest.len();
            match self.parts.next().await {
                None => return Ok(None),
                Some(Err(_)) => return Err("The connection to the Node API ended".into()),
                Some(Ok(part)) if self.rest.len() + part.len() > MAX_ACTION_ANSWER => {
                    return Err("The answer is too large".into());
                }
                Some(Ok(part)) => self.rest.extend_from_slice(&part),
            }
        }
    }
}
