//! Requests for routes that are not ported reach Node as they were sent, and
//! its answers come back the same way. Needs `TEST_DATABASE_URL`, see
//! `parity.rs`.

mod common;

use std::{
    convert::Infallible,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Request, WebSocketUpgrade, ws::Message},
    http::HeaderMap,
    response::Response,
    routing::{any, get},
};
use common::{Service, token};
use futures_util::{SinkExt, StreamExt, stream};
use reqwest::Method;
use rigo_api::rate::Limiter;
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};
use tokio_tungstenite::{connect_async, tungstenite};

async fn echo(request: Request) -> Json<Value> {
    let (parts, body) = request.into_parts();
    let size = axum::body::to_bytes(body, usize::MAX).await.unwrap().len();
    let headers: Value = parts
        .headers
        .iter()
        .map(|(name, value)| (name.to_string(), Value::from(value.to_str().unwrap())))
        .collect::<serde_json::Map<_, _>>()
        .into();
    Json(json!({ "method": parts.method.as_str(), "uri": parts.uri.to_string(), "headers": headers, "size": size }))
}

async fn socket(upgrade: WebSocketUpgrade, headers: HeaderMap) -> Response {
    let protocol = headers["sec-websocket-protocol"].to_str().unwrap().to_owned();
    upgrade.protocols(["vite-hmr"]).on_upgrade(|mut socket| async move {
        socket.send(Message::text(protocol)).await.unwrap();
        while let Some(Ok(Message::Text(text))) = socket.recv().await {
            socket.send(Message::Text(text)).await.unwrap();
        }
    })
}

/// Sets the flag when it is dropped: the reader has gone.
struct Gone(Arc<AtomicBool>);

impl Drop for Gone {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn endless(gone: Arc<AtomicBool>) -> Router {
    let stream = move || {
        let gone = Gone(gone.clone());
        async move {
            let events = stream::unfold(gone, |gone| async {
                sleep(Duration::from_millis(20)).await;
                Some((Ok::<_, Infallible>(Bytes::from("data: x\n\n")), gone))
            });
            Response::builder().header("content-type", "text/event-stream").body(Body::from_stream(events)).unwrap()
        }
    };
    Router::new().route("/preview/ws", any(socket)).route("/stream", get(stream)).fallback(echo)
}

#[tokio::test]
async fn requests_arrive_as_they_were_sent() {
    let Some(service) = Service::with(None, endless(Arc::default())).await else { return };
    // Bigger than what a ported route would read.
    let body = "x".repeat(5 * 1024 * 1024);
    let request = service.request(Method::PUT, "/projects/a%2Fb/files/?q=1&q=%20").bearer_auth("t");
    let request = request.header("x-custom", "yes").header("connection", "x-private").header("x-private", "1");
    let answer = request.body(body).send().await.unwrap();
    assert!(!answer.headers().contains_key("x-frame-options"), "Node sets the headers of its answers");
    let answer: Value = answer.json().await.unwrap();
    assert_eq!(answer["method"], "PUT");
    assert_eq!(answer["uri"], "/projects/a%2Fb/files/?q=1&q=%20");
    assert_eq!(answer["size"], 5 * 1024 * 1024);
    assert_eq!(answer["headers"]["x-custom"], "yes");
    assert_eq!(answer["headers"]["authorization"], "Bearer t");
    assert_eq!(answer["headers"]["host"], service.address());
    assert_eq!(answer["headers"]["x-private"], Value::Null);
    // From this machine, as Node saw before.
    assert_eq!(answer["headers"]["x-real-ip"], Value::Null);

    // Ported paths, but not these methods.
    for (method, path) in [(Method::PUT, "/folders"), (Method::OPTIONS, "/folders/"), (Method::GET, "/folders/a/b")] {
        let answer: Value = service.request(method.clone(), path).send().await.unwrap().json().await.unwrap();
        assert_eq!((&answer["method"], &answer["uri"]), (&method.as_str().into(), &path.into()));
    }
    service.stop().await;
}

#[tokio::test]
async fn streams_are_not_held_back_and_end_with_the_reader() {
    let gone = Arc::new(AtomicBool::new(false));
    let Some(service) = Service::with(None, endless(gone.clone())).await else { return };
    let mut answer = service.request(Method::GET, "/stream").send().await.unwrap();
    assert_eq!(answer.chunk().await.unwrap().unwrap(), "data: x\n\n");
    assert!(!gone.load(Ordering::SeqCst));
    drop(answer);
    let ended = async {
        while !gone.load(Ordering::SeqCst) {
            sleep(Duration::from_millis(10)).await;
        }
    };
    timeout(Duration::from_secs(5), ended).await.expect("Node still sends to nobody");
    service.stop().await;
}

#[tokio::test]
async fn upgrades_pass_through() {
    use tungstenite::client::IntoClientRequest;
    let Some(service) = Service::with(None, endless(Arc::default())).await else { return };
    let mut request = format!("ws://{}/preview/ws", service.address()).into_client_request().unwrap();
    request.headers_mut().insert("sec-websocket-protocol", "vite-hmr".parse().unwrap());
    let (mut socket, answer) = connect_async(request).await.unwrap();
    assert_eq!(answer.headers()["sec-websocket-protocol"], "vite-hmr");
    assert_eq!(socket.next().await.unwrap().unwrap().to_text().unwrap(), "vite-hmr");
    let long = "y".repeat(300_000);
    socket.send(tungstenite::Message::text(&long)).await.unwrap();
    assert_eq!(socket.next().await.unwrap().unwrap().to_text().unwrap(), long);
    service.stop().await;
}

#[tokio::test]
async fn clients_that_ask_too_much_are_told_to_wait() {
    let limiter = Limiter::new(2, Duration::from_secs(60));
    let Some(service) = Service::with(Some(limiter), Router::new()).await else { return };
    let ask = async |client: &str| {
        let request = service.request(Method::GET, "/folders").header("x-real-ip", client);
        let answer = request.send().await.unwrap();
        (answer.status().as_u16(), answer.headers().contains_key("retry-after"))
    };
    assert_eq!(ask("203.0.113.1").await, (401, false));
    assert_eq!(ask("203.0.113.1").await, (401, false));
    assert_eq!(ask("203.0.113.1").await, (429, true));
    assert_eq!(ask("203.0.113.2").await, (401, false));
    service.stop().await;
}

/// Memory must return to where it was, whatever clients do.
#[tokio::test]
async fn traffic_leaves_no_memory_behind() {
    let Some(mut service) = Service::with(None, endless(Arc::default())).await else { return };
    service.seed().await;
    let resident = || {
        let pages = std::fs::read_to_string("/proc/self/statm").unwrap();
        pages.split(' ').nth(1).unwrap().parse::<u64>().unwrap() * 4
    };
    let chat = "/team-chat/20000000-0000-4000-8000-000000000001";
    let body = "z".repeat(200_000);
    let mut round = async || {
        for _ in 0..40 {
            let ported = service.request(Method::POST, chat).bearer_auth(token("ani"));
            let ported = ported.json(&json!({ "content": &body[..1000] })).send();
            let list = service.request(Method::GET, chat).bearer_auth(token("ani")).send();
            let refused = service.request(Method::POST, chat).bearer_auth("x").body(body.clone()).send();
            let passed = service.request(Method::POST, "/other").body(body.clone()).send();
            let stream = service.request(Method::GET, "/stream").send();
            let (ported, list, _, passed, stream) = tokio::join!(ported, list, refused, passed, stream);
            assert_eq!(ported.unwrap().status(), 201);
            assert_eq!(list.unwrap().bytes().await.unwrap()[..9], *b"{\"data\":[");
            passed.unwrap().bytes().await.unwrap();
            drop(stream);
            service.messages.recv().await.unwrap();
        }
    };
    for _ in 0..10 {
        round().await;
    }
    let before = resident();
    for _ in 0..30 {
        round().await;
    }
    let after = resident();
    println!("{before} kB, then {after} kB");
    assert!(after < before + 6 * 1024, "grew from {before} to {after} kB");
    service.stop().await;
}
