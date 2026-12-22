//! Every ported route must answer like the original. `cases.json` has the
//! requests and `expected.json` what the original answered. Needs a Postgres
//! server where it may create databases:
//!
//!     TEST_DATABASE_URL=postgres://user@localhost/postgres cargo test -p rigo-api
//!
//! The original's internal routes also asked for a user's token, which the
//! WebSocket server does not have, so those requests have one here.
//!
//! To record the answers of a running API instead, which sends its messages to
//! port 4998, set `RECORD_URL` to its address and `TEST_DATABASE_URL` to its
//! database, whose contents are deleted, and `DOABLE_PROJECTS_DIR` to its folder
//! with projects. `ONLY=skills,rules` leaves the answers of other groups, whose
//! routes the original may not have any more. It also compares only those.

mod common;

use std::{collections::HashMap, time::Duration};

use common::{Service, token};
use regex::{Captures, Regex};
use reqwest::Method;
use serde_json::{Map, Value, json};

const FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/expected.json");

/// Of the project that `write_shop` makes.
const COMMITS: [&str; 3] = [
    "bd06f7d64ec62811dd5c4f0c3ec1e9fc451870f9",
    "0d3eae67540f757b89a69b496d8409e8924c8803",
    "4ef7a5056f3099770695b0cbd98f259a0ad33ca8",
];

/// Headers that are part of the answer. The others say when, or are of the
/// connection.
fn headers(response: &reqwest::Response) -> Value {
    let ignored = ["date", "connection", "keep-alive", "content-length", "transfer-encoding", "server-timing"];
    let mut headers = Map::new();
    for name in response.headers().keys().filter(|name| !ignored.contains(&name.as_str())) {
        let values: Vec<_> = response.headers().get_all(name).iter().filter_map(|value| value.to_str().ok()).collect();
        headers.insert(name.to_string(), values.join(", ").into());
    }
    headers.sort_keys();
    if headers.get("x-request-id").and_then(Value::as_str).is_some_and(|id| id.starts_with("req_") && id.len() == 20) {
        headers["x-request-id"] = "<new>".into();
    }
    headers.into()
}

/// Ids and times made while running differ each time. Ids become `<id 1>` and
/// so on, so that it still shows where the same one comes back.
fn settle(value: &Value, ids: &mut HashMap<String, usize>) -> Value {
    let id = Regex::new("[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}").unwrap();
    let text = value.to_string();
    let text = id.replace_all(&text, |found: &Captures| {
        if found[0].contains("-0000-4000-8000-") {
            return found[0].to_owned();
        }
        let next = ids.len() + 1;
        format!("<id {}>", ids.entry(found[0].to_owned()).or_insert(next))
    });
    let jwt = Regex::new(r"eyJ[\w-]+\.[\w-]+\.[\w-]+").unwrap();
    let text = jwt.replace_all(&text, "<token>");
    let key = Regex::new("dpk_([cs])_[A-Za-z0-9_-]{32}").unwrap();
    let text = key.replace_all(&text, "<key $1>");
    // Its start, as shown in lists.
    let start = Regex::new("dpk_([cs])_[A-Za-z0-9_-]{2}\"").unwrap();
    let text = start.replace_all(&text, "<start $1>\"");
    // Of bundles, which say when they were made.
    let hash = Regex::new(r#""[0-9a-f]{64}""#).unwrap();
    let text = hash.replace_all(&text, "\"<hash>\"");
    // Of new commits. The others are from the first days of a year.
    let commit = Regex::new("[0-9a-f]{40}").unwrap();
    let text = commit.replace_all(&text, |found: &Captures| {
        if COMMITS.contains(&&found[0]) { found[0].to_owned() } else { "<commit>".to_owned() }
    });
    let short = Regex::new(r#""shortSha":"([0-9a-f]+)""#).unwrap();
    let text = short.replace_all(&text, |found: &Captures| {
        let known = COMMITS.iter().any(|sha| sha.starts_with(&found[1]));
        if known { found[0].to_owned() } else { "\"shortSha\":\"<short>\"".to_owned() }
    });
    let duration = Regex::new(r#""duration":\d+"#).unwrap();
    let text = duration.replace_all(&text, "\"duration\":0");
    let latency = Regex::new(r#""(latencyMs|health_latency_ms)":\d+"#).unwrap();
    let text = latency.replace_all(&text, "\"$1\":0");
    let elapsed = Regex::new(r#""elapsed_ms":\d+"#).unwrap();
    let text = elapsed.replace_all(&text, "\"elapsed_ms\":0");
    let today = chrono::Utc::now().format("\"%Y-%m-%d\"").to_string();
    let text = text.replace(&today, "\"<today>\"");
    // In a CSV file.
    let line = Regex::new(&format!(r"\\n{}-\d\dT[\d:.]+Z,", chrono::Utc::now().format("%Y-%m"))).unwrap();
    let text = line.replace_all(&text, "\\n<now>,");
    let now = Regex::new(&format!(r#""{}-\d\dT\d\d:\d\d:\d\d(\.\d{{3}}Z|\+00:00)""#, chrono::Utc::now().format("%Y-%m"))).unwrap();
    serde_json::from_str(&now.replace_all(&text, "\"<now>\"")).unwrap()
}

/// The files and the history of a project. The ids of its commits are the same
/// every time, and are in the cases.
fn write_shop(service: &Service) {
    const SHOP: &str = "20000000-0000-4000-8000-000000000001";
    let root = service.write(
        SHOP,
        &[
            ("package.json", br#"{"dependencies":{"lodash":"^3.1.0","express":"4.1.0","axios":"~0.9.1"}}"#),
            ("src/a.js", b"let password = 'hunter2hunter2';\neval(x);\n// eval(y)\nfetch('http://localhost/');\n"),
            ("src/b.ts", b"  el.innerHTML = 'http://a.example/' + x;\nconst key = 'AKIAABCDEFGHIJKLMNOP';\n"),
            ("node_modules/x.js", b"eval(x)"),
            ("yarn.lock", b"x"),
            ("README.md", b"eval(x)"),
        ],
    );
    let git = |day: u32, args: &[&str]| {
        let mut command = std::process::Command::new("git");
        command.current_dir(&root).args(["-c", "commit.gpgSign=false", "-c", "user.name=Doable", "-c", "user.email=noreply@doable.me"]).args(args);
        for name in ["GIT_AUTHOR_DATE", "GIT_COMMITTER_DATE"] {
            command.env(name, format!("2026-01-0{day}T03:04:05Z"));
        }
        assert!(command.output().unwrap().status.success(), "{args:?}");
    };
    service.write("20000000-0000-4000-8000-000000000009", &[("package.json", b"{}"), ("new.txt", b"new")]);
    std::fs::write(root.join(".gitignore"), "node_modules/\n*.lock\n").unwrap();
    git(1, &["init", "-b", "main"]);
    git(1, &["add", "-A"]);
    git(1, &["commit", "-m", "Initial commit\n\nDoable-Type: init"]);
    std::fs::write(root.join("src/b.ts"), "export {};\n").unwrap();
    git(2, &["commit", "-am", "Make it simple\n\nDoable-Type: ai\nDoable-Session: message-1"]);
    std::fs::write(root.join("README.md"), "# Shop\n").unwrap();
    git(3, &["commit", "-am", "Say what it is"]);
}

#[tokio::test]
async fn answers_like_the_original() {
    let Some(mut service) = Service::start().await else { return };
    let cases: Value = serde_json::from_str(include_str!("cases.json")).unwrap();
    let only = std::env::var("ONLY").ok();
    let mut found = Map::new();
    for (group, cases) in cases.as_object().unwrap() {
        if only.as_ref().is_some_and(|only| !only.split(',').any(|name| name == group)) {
            continue;
        }
        service.seed().await;
        if ["security", "versions", "files"].contains(&group.as_str()) {
            write_shop(&service);
        }
        let mut ids = HashMap::new();
        let mut answers = Vec::new();
        for case in cases.as_array().unwrap() {
            let method: Method = case["method"].as_str().unwrap().parse().unwrap();
            let mut request = service.request(method, case["path"].as_str().unwrap());
            if let Some(user) = case["user"].as_str() {
                request = request.bearer_auth(token(user));
            }
            for (name, value) in case["headers"].as_object().into_iter().flatten() {
                request = request.header(name, value.as_str().unwrap());
            }
            if let Some(body) = case["raw"].as_str() {
                request = request.header("content-type", case["type"].as_str().unwrap()).body(body.to_owned());
            } else if let Some(body) = case.get("body") {
                request = request.json(body);
            }
            // Reading sends nothing.
            let wait = Duration::from_millis(if case["method"] == "GET" { 0 } else { 60 });
            let response = request.send().await.unwrap();
            let mut answer = json!({ "status": response.status().as_u16(), "headers": headers(&response) });
            let body = response.text().await.unwrap();
            if body.is_empty() {
                answer["headers"].as_object_mut().unwrap().remove("content-type");
            }
            answer["body"] = serde_json::from_str(&body).unwrap_or(Value::from(body));
            if let Ok(Some(message)) = tokio::time::timeout(wait, service.messages.recv()).await {
                answer["message"] = message;
            }
            answers.push(settle(&answer, &mut ids));
        }
        found.insert(group.clone(), answers.into());
    }

    let recording = service.recording();
    service.stop().await;
    let mut expected: Value = serde_json::from_str(&std::fs::read_to_string(FILE).unwrap()).unwrap();
    if recording {
        expected.as_object_mut().unwrap().extend(found);
        std::fs::write(FILE, serde_json::to_string_pretty(&expected).unwrap() + "\n").unwrap();
        return;
    }
    let mut wrong = 0;
    for (group, answers) in &found {
        for (index, answer) in answers.as_array().unwrap().iter().enumerate() {
            let old = &expected[group][index];
            if old != answer {
                wrong += 1;
                println!("{}\n  was {old}\n  now {answer}", cases[group][index]);
            }
        }
    }
    assert_eq!(wrong, 0, "answers differ from the original");
}
