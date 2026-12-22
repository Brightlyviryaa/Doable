//! What the service answers itself, whatever is asked: nothing reaches Node
//! from outside. Needs `TEST_DATABASE_URL`, see `parity.rs`.

mod common;

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::Router;
use common::{Service, token};
use reqwest::Method;
use rigo_api::rate::Limiter;
use serde_json::{Value, json};

#[tokio::test]
async fn nothing_from_outside_reaches_node() {
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    let node = Router::new().fallback(move || {
        count.fetch_add(1, Ordering::SeqCst);
        async { "node" }
    });
    let Some(service) = Service::with(None, node).await else { return };
    for (method, path) in [
        (Method::GET, "/nothing"),
        (Method::PUT, "/folders"),
        (Method::GET, "/folders/a/b"),
        (Method::POST, "/internal/preview"),
        (Method::POST, "/internal/actions"),
    ] {
        let answer = service.request(method, path).header("x-internal-secret", "x").body("{}").send().await.unwrap();
        assert_eq!(answer.status(), 404, "{path}");
        assert!(answer.headers().contains_key("x-frame-options"), "{path}");
        assert_eq!(answer.json::<Value>().await.unwrap(), json!({ "error": "Not Found", "path": path }));
    }
    assert_eq!(asked.load(Ordering::SeqCst), 0);

    // Browsers ask before they send something from the web app.
    let ask = async |origin: &str| {
        let request = service.request(Method::OPTIONS, "/folders").header("origin", origin);
        request.header("access-control-request-method", "PATCH").send().await.unwrap()
    };
    let answer = ask("http://localhost:3000").await;
    assert_eq!(answer.status(), 204);
    assert_eq!(answer.headers()["access-control-allow-origin"], "http://localhost:3000");
    assert!(answer.headers()["access-control-allow-methods"].to_str().unwrap().contains("PATCH"));
    let answer = ask("https://elsewhere.example").await;
    assert_ne!(answer.headers().get("access-control-allow-origin").map(|o| o.as_bytes()), Some(&b"https://elsewhere.example"[..]));

    for path in ["/health", "/health/live", "/health/ready"] {
        assert_eq!(service.request(Method::GET, path).send().await.unwrap().status(), 200, "{path}");
    }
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
    let Some(mut service) = Service::with(None, Router::new()).await else { return };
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
            let missing = service.request(Method::POST, "/other").body(body.clone()).send();
            let (ported, list, _, missing) = tokio::join!(ported, list, refused, missing);
            assert_eq!(ported.unwrap().status(), 201);
            assert_eq!(list.unwrap().bytes().await.unwrap()[..9], *b"{\"data\":[");
            missing.unwrap().bytes().await.unwrap();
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
