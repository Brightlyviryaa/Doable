//! Nothing may pile up: neither memory over many questions and people, nor
//! Chromes and their folders once the server is gone.
#![cfg(target_os = "linux")]

use std::{fs, path::Path, process::Stdio, time::{Duration, Instant}};

use axum::{Router, response::Html, routing::{get, post}};
use reqwest::Client;
use serde_json::{Value, json};
use tokio::{net::TcpListener, process::{Child, Command}, time::sleep};

const PAGE: &str = r#"{"SNlM0e":"token:1","FdrFJe":"-5","cfb2h":"boq_labs-tailwind-1"}"#;

fn resident_kb(server: &Child) -> u64 {
    let status = fs::read_to_string(format!("/proc/{}/status", server.id().unwrap())).unwrap();
    let line = status.lines().find(|line| line.starts_with("VmRSS")).unwrap();
    line.split_whitespace().nth(1).unwrap().parse().unwrap()
}

/// Programs started with this server's folder: Chrome and its helpers.
fn chromes(folder: &Path) -> usize {
    let folder = folder.to_str().unwrap().as_bytes();
    let programs = fs::read_dir("/proc").unwrap().flatten().filter_map(|entry| fs::read(entry.path().join("cmdline")).ok());
    programs.filter(|line| line.windows(folder.len()).any(|part| part == folder)).count()
}

/// Browsers among them: those that are not helpers of another.
fn browsers(folder: &Path) -> usize {
    fs::read_dir(folder).unwrap().count()
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_left_behind() {
    if !rigo_chrome::is_installed() {
        eprintln!("skipped: there is no Chrome");
        return;
    }
    let one = |number: usize| {
        json!(["A title ".repeat(20), [[["s"], "A video", [0, 0, 0, 0, 0, ["https://youtu.be/1"]]]], format!("{number:08}-0000-4000-8000-000000000000")])
    };
    let list = json!([(0..300).map(one).collect::<Vec<_>>()]).to_string();
    let list = format!(")]}}'\n\n9\n{}\n", json!([["wrb.fr", "wXbhsf", list, null, null, null, "generic"]]));
    let google = Router::new()
        .route("/", get(|| async { Html(PAGE) }))
        .route("/_/LabsTailwindUi/data/batchexecute", post(|_: String| async move { list }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, google).await.unwrap() });
    // Free a moment ago.
    let port = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();

    let folder = tempfile::tempdir().unwrap();
    let (temporary, data) = (folder.path().join("t"), folder.path().join("d"));
    fs::create_dir(&temporary).unwrap();
    let mut server = Command::new(env!("CARGO_BIN_EXE_rigo-notebooks"))
        .envs([("NOTEBOOKLM_URL", &*base), ("NOTEBOOKLM_PORT", &*port.to_string()), ("RUST_LOG", "warn")])
        .envs([("TMPDIR", &temporary), ("NOTEBOOKLM_DATA_DIR", &data)])
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let client = Client::builder().no_proxy().build().unwrap();
    let url = format!("http://127.0.0.1:{port}");
    while client.get(format!("{url}/health")).send().await.is_err() {
        sleep(Duration::from_millis(20)).await;
    }
    let sync = async |token: &str| {
        let cookie = json!({ "name": "SID", "value": "v".repeat(3000), "domain": "127.0.0.1", "path": "/" });
        let body = json!({ "user_token": token, "cookies": [cookie] });
        let answer = client.post(format!("{url}/sync-cookies")).json(&body).send().await.unwrap();
        assert!(answer.status().is_success(), "{answer:?}");
    };
    let ask = async |token: &str| {
        let params = json!({ "name": "list_notebooks", "arguments": { "user_token": token } });
        let message = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params });
        let answer = client.post(format!("{url}/mcp")).json(&message).send().await.unwrap().json::<Value>().await.unwrap();
        assert!(answer.to_string().contains("300 Notebook(s)"), "{answer}");
    };
    let mut sizes = Vec::new();
    for round in 0..8 {
        // New cookies need a new Chrome, and more people than there may be.
        for person in ["a", "b"] {
            sync(person).await;
            for _ in 0..15 {
                ask(person).await;
            }
        }
        for number in 0..600 {
            sync(&format!("{round} {number}")).await;
            let events = client.get(format!("{url}/auth-events?user_token={round}-{number}")).send().await.unwrap();
            drop(events);
        }
        sizes.push(resident_kb(&server));
        assert!(browsers(&temporary) <= 2, "one Chrome for each who asks");
    }
    println!("{sizes:?} kB");
    let (warm, last) = (*sizes[..3].iter().max().unwrap(), sizes[7]);
    assert!(last < warm + warm / 10 + 2048, "grew from {warm} kB to {last} kB");

    // Seven people take turns with five Chromes.
    for person in 0..7 {
        sync(&format!("p{person}")).await;
        ask(&format!("p{person}")).await;
    }
    assert_eq!(browsers(&temporary), 5);
    let id = server.id().unwrap().to_string();
    assert!(Command::new("kill").arg(&id).status().await.unwrap().success());
    server.wait().await.unwrap();
    let start = Instant::now();
    while chromes(&temporary) > 0 {
        assert!(start.elapsed() < Duration::from_secs(15), "a Chrome is left");
        sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(browsers(&temporary), 0, "files are left");
}
