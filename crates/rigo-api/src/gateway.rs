//! Passes requests on to the Node API: bodies as streams in both directions,
//! and upgrades, which previews use to reload.

use std::{net::SocketAddr, time::Duration};

use axum::{
    body::{Body, BodyDataStream, to_bytes},
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, HeaderValue, Uri, header, uri::PathAndQuery},
    response::{IntoResponse, Response},
};
use futures_util::StreamExt;
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::{TokioExecutor, TokioIo, TokioTimer},
};
use serde_json::Value;
use tokio::{io::copy_bidirectional, time::timeout};

use crate::{
    Shared,
    http::unavailable,
    limits::{ACTION_TIMEOUT, CONNECT_TIMEOUT, MAX_ACTION_ANSWER, NODE_IDLE, NODE_IDLE_CONNECTIONS},
};

pub struct Gateway {
    client: Client<HttpConnector, Body>,
    /// Host and port of Node.
    node: String,
}

/// About one connection, not the request.
const HOP: [&str; 7] =
    ["connection", "keep-alive", "proxy-connection", "te", "trailer", "transfer-encoding", "upgrade"];

fn remove_hop(headers: &mut HeaderMap) {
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

fn upgrade(headers: &HeaderMap) -> Option<HeaderValue> {
    let wanted = headers.get(header::CONNECTION)?.to_str().ok()?.to_lowercase().contains("upgrade");
    headers.get(header::UPGRADE).filter(|_| wanted).cloned()
}

fn keep_upgrade(headers: &mut HeaderMap, protocol: HeaderValue) {
    headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
    headers.insert(header::UPGRADE, protocol);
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

    async fn pass(&self, mut request: Request) -> Response {
        let path = request.uri().path_and_query().cloned().unwrap_or(PathAndQuery::from_static("/"));
        let uri = Uri::builder().scheme("http").authority(&*self.node).path_and_query(path).build();
        let Ok(uri) = uri else { return unavailable("Bad gateway") };
        *request.uri_mut() = uri;

        let peer = request.extensions().get::<ConnectInfo<SocketAddr>>().map(|ConnectInfo(peer)| peer.ip());
        let browser = hyper::upgrade::on(&mut request);
        let headers = request.headers_mut();
        let protocol = upgrade(headers);
        remove_hop(headers);
        // This server has answered it already.
        headers.remove(header::EXPECT);
        if let Some(protocol) = protocol.clone() {
            keep_upgrade(headers, protocol);
        }
        // Node sees only this program's address. Say who asked, unless a proxy
        // in front did.
        let known = ["x-real-ip", "cf-connecting-ip"].iter().any(|name| headers.contains_key(*name));
        if let Some(peer) = peer.filter(|peer| !known && !peer.is_loopback())
            && let Ok(peer) = HeaderValue::from_str(&peer.to_string())
        {
            headers.insert("x-real-ip", peer);
        }

        let mut response = match self.client.request(request).await {
            Ok(response) => response,
            Err(error) => {
                tracing::warn!("no answer from the Node API: {error:?}");
                return unavailable("The API is starting or not reachable. Try again in a moment.");
            }
        };
        let node = hyper::upgrade::on(&mut response);
        let switched = response.status() == axum::http::StatusCode::SWITCHING_PROTOCOLS;
        let accepted = upgrade(response.headers());
        remove_hop(response.headers_mut());
        if let Some(protocol) = accepted.filter(|_| switched && protocol.is_some()) {
            keep_upgrade(response.headers_mut(), protocol);
            tokio::spawn(async move {
                let Ok((browser, node)) = tokio::try_join!(browser, node) else { return };
                let _ = copy_bidirectional(&mut TokioIo::new(browser), &mut TokioIo::new(node)).await;
            });
        }
        response.into_response()
    }

    /// The same, but it tells what happens in the meantime: one value per line.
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

pub async fn pass(State(app): State<Shared>, request: Request) -> Response {
    app.gateway.pass(request).await
}
