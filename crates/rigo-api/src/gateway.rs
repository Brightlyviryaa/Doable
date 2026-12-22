//! Passes requests on to the Node API: bodies as streams in both directions,
//! and upgrades, which previews use to reload.

use std::net::SocketAddr;

use axum::{
    body::Body,
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, HeaderValue, Uri, header, uri::PathAndQuery},
    response::{IntoResponse, Response},
};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::{TokioExecutor, TokioIo, TokioTimer},
};
use tokio::io::copy_bidirectional;

use crate::{
    Shared,
    http::unavailable,
    limits::{CONNECT_TIMEOUT, NODE_IDLE, NODE_IDLE_CONNECTIONS},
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
}

pub async fn pass(State(app): State<Shared>, request: Request) -> Response {
    app.gateway.pass(request).await
}
