//! Asks everything that can be read and has turns with the AI, again and again,
//! and checks that nothing stays behind. Alone in its file, because it counts
//! the memory of the whole process.
//!
//! `cargo test --release -p rigo-api --test leak -- --nocapture` shows the
//! numbers.

mod common;
#[path = "../../rigo-agent/tests/support/mod.rs"]
mod support;

use std::{fs, time::Duration};

use common::{Service, token};
use reqwest::Method;
use rigo_api::params;
use serde_json::{Value, json};
use stats_alloc::{INSTRUMENTED_SYSTEM, StatsAlloc};
use support::{Dir, FakeModel};

#[global_allocator]
static MEMORY: &StatsAlloc<std::alloc::System> = &INSTRUMENTED_SYSTEM;

const PROJECT: &str = "20000000-0000-4000-8000-000000000001";
const PROVIDER: &str = "e2000000-0000-4000-8000-000000000001";
/// The first ones fill what is kept on purpose.
const ROUNDS: usize = 10;
const WARM: usize = 7;

#[derive(Clone, Copy, Debug)]
struct Usage {
    /// Bytes in use.
    live: usize,
    tasks: usize,
    files: usize,
}

fn usage() -> Usage {
    let stats = MEMORY.stats();
    Usage {
        live: stats.bytes_allocated - stats.bytes_deallocated,
        tasks: tokio::runtime::Handle::current().metrics().num_alive_tasks(),
        files: fs::read_dir("/dev/fd").unwrap().count(),
    }
}

async fn read_all(service: &Service, cases: &Value) {
    for case in cases.as_object().unwrap().values().flat_map(|group| group.as_array().unwrap()) {
        if case["method"] != "GET" {
            continue;
        }
        let mut request = service.request(Method::GET, case["path"].as_str().unwrap()).timeout(Duration::from_secs(5));
        if let Some(user) = case["user"].as_str() {
            request = request.bearer_auth(token(user));
        }
        // Some never end, and are left.
        if let Ok(answer) = request.send().await {
            let _ = answer.bytes().await;
        }
    }
}

async fn talk(service: &Service, round: usize) {
    let path = format!("/projects/{PROJECT}/chat");
    let say = async |text: &str| {
        let body = json!({ "content": text, "mode": "agent" });
        let request = service.request(Method::POST, &path).timeout(Duration::from_secs(90));
        request.bearer_auth(token("ani")).json(&body).send().await.unwrap()
    };
    let file = json!({ "path": format!("/app/made-{round}.txt"), "content": "new".repeat(1000) });
    for text in ["hello", "flood 300", &format!("call create_file {file}"), "fail"] {
        let answer = say(text).await;
        assert_eq!(answer.status(), 200, "{text}");
        answer.text().await.unwrap();
    }
    // Someone who goes away, and then stops it.
    let mut answer = say("hang").await;
    answer.chunk().await.unwrap();
    drop(answer);
    service.send(Method::POST, &format!("{path}/abort"), "ani", json!({})).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (status, _) = service.send(Method::DELETE, &path, "ani", json!({})).await;
    assert_eq!(status, 200);
}

/// Names and addresses that nobody has.
async fn knock(service: &Service, round: usize) {
    // Checking a password takes long on purpose.
    for number in 0..3 {
        let body = json!({ "email": format!("{round}-{number}@example.com"), "password": "wrong wrong" });
        service.request(Method::POST, "/auth/login").json(&body).send().await.unwrap();
    }
    for number in 0..100 {
        service.request(Method::GET, &format!("/nowhere/{round}/{number}")).send().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_stays_behind() {
    let dir = Dir::new("api-leak");
    let Some(mut service) = Service::with_ai(&dir.0.join("state")).await else { return };
    service.seed().await;
    // The WebSocket server listens.
    let mut messages = std::mem::replace(&mut service.messages, tokio::sync::mpsc::channel(1).1);
    tokio::spawn(async move { while messages.recv().await.is_some() {} });
    let model = FakeModel::start().await;
    service.write_vite(PROJECT);
    let url = model.config().provider.unwrap().base_url;
    let provider = "UPDATE ai_providers SET is_valid = true, provider_type = 'openai', wire_api = 'completions', base_url = $1,
        encrypted_api_key = pgp_sym_encrypt('k', 'doable-dev-encryption-key') WHERE id = $2";
    service.db.all(provider, params![url, PROVIDER]).await.unwrap();
    let settings = "INSERT INTO workspace_ai_settings (workspace_id, default_source, default_provider_id, default_provider_model)
        VALUES ('10000000-0000-4000-8000-000000000001', 'custom', $1, 'gpt-x') ON CONFLICT (workspace_id) DO UPDATE SET
        default_source = 'custom', default_provider_id = $1, default_provider_model = 'gpt-x', enforce_ai = false";
    service.db.all(settings, params![PROVIDER]).await.unwrap();
    service.db.all("DELETE FROM user_ai_preferences", &[]).await.unwrap();

    let cases: Value = serde_json::from_str(include_str!("cases.json")).unwrap();
    let mut rounds = Vec::new();
    for round in 0..ROUNDS {
        read_all(&service, &cases).await;
        talk(&service, round).await;
        knock(&service, round).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        let now = usage();
        println!("{now:?}");
        rounds.push(now);
    }
    let most = |of: fn(&Usage) -> usize| rounds[..WARM].iter().map(of).max().unwrap();
    let last = rounds[ROUNDS - 1];
    if let Some(app) = &service.app {
        app.turns.stop_all().await;
        app.ai.engines.shut_down().await;
    }
    service.stop().await;
    assert!(last.live < most(|usage| usage.live) + 256 * 1024, "memory grows: {rounds:#?}");
    assert!(last.tasks <= most(|usage| usage.tasks) + 2, "tasks are left: {rounds:#?}");
    assert!(last.files <= most(|usage| usage.files) + 4, "files are left open: {rounds:#?}");
}
