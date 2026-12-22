//! Turns of the AI, with its real runtime, and stand-ins for the model and Node.

mod common;
#[path = "../../rigo-agent/tests/support/mod.rs"]
mod support;

use std::{sync::{Arc, atomic::{AtomicUsize, Ordering::Relaxed}}, time::Duration};

use axum::{Json, Router, extract::State, http::{HeaderMap, StatusCode}, response::IntoResponse, routing::post};
use common::{Service, token};
use parking_lot::Mutex;
use reqwest::Method;
use rigo_api::{db::Db, params};
use serde_json::{Value, json};
use support::{Dir, FakeModel, within};

const PROJECT: &str = "20000000-0000-4000-8000-000000000001";
const PROVIDER: &str = "e2000000-0000-4000-8000-000000000001";

#[derive(Default)]
struct Node {
    called: Mutex<Vec<Value>>,
    /// Errors that the preview shows, one for each time that it is looked at.
    broken: Mutex<Vec<&'static str>>,
    folder: Mutex<std::path::PathBuf>,
    /// How often a server of tools was connected to.
    greeted: AtomicUsize,
}

fn node(state: Arc<Node>) -> Router {
    let preview = async |State(node): State<Arc<Node>>, Json(asked): Json<Value>| {
        Json(match asked["do"].as_str() {
            Some("probe") => node.broken.lock().pop().map_or(json!({}), |error| json!({ "kind": "blank-root", "message": error })),
            // Nothing answers there.
            _ => json!({ "port": 1, "taken": false }),
        })
    };
    let actions = async || Json(json!([
        { "name": "ask_chatgpt", "displayName": "Ask", "description": "", "props": { "prompt": { "type": "LONG_TEXT", "required": true } } },
        { "name": "lost", "displayName": "Lost", "description": "Fails", "props": {} },
    ]));
    let action = async |State(node): State<Arc<Node>>, Json(asked): Json<Value>| {
        let lost = asked["actionName"] == "lost";
        node.called.lock().push(asked);
        Json(if lost {
            json!({ "success": false, "output": null, "error": "Not connected to OpenAI. Please connect the integration first." })
        } else {
            json!({ "success": true, "output": { "answer": 42 } })
        })
    };
    let database = async |State(node): State<Arc<Node>>, Json(asked): Json<Value>| {
        node.called.lock().push(asked);
        Json(json!({ "ok": true, "rows": [{ "one": 1 }], "rowCount": 1, "fields": [], "truncated": false }))
    };
    Router::new()
        .route("/internal/actions", post(actions))
        .route("/internal/action", post(action))
        .route("/internal/database", post(database))
        .route("/internal/preview", post(preview))
        .with_state(state)
}

/// A server of the Model Context Protocol. It forgets who is there when it is
/// asked to.
fn tool_server(state: Arc<Node>) -> Router {
    let answer = async |State(node): State<Arc<Node>>, headers: HeaderMap, Json(asked): Json<Value>| {
        let reply = |result: Value| Json(json!({ "jsonrpc": "2.0", "id": asked["id"], "result": result })).into_response();
        if asked["method"] == "initialize" {
            let session = node.greeted.fetch_add(1, Relaxed).to_string();
            return ([("mcp-session-id", session)], reply(json!({ "capabilities": {} }))).into_response();
        }
        if headers["mcp-session-id"] != (node.greeted.load(Relaxed) - 1).to_string() {
            return StatusCode::NOT_FOUND.into_response();
        }
        let given = &asked["params"]["arguments"];
        let text = |text: String| json!({ "type": "text", "text": text });
        match (asked["method"].as_str(), asked["params"]["name"].as_str()) {
            (Some("tools/list"), _) => {
                let tool = |name: &str, fields: Value, required: Value| json!({
                    "name": name, "description": "A tool", "inputSchema": { "type": "object", "properties": fields, "required": required },
                });
                reply(json!({ "tools": [
                    tool("make_page", json!({}), json!([])),
                    tool("list_rows", json!({}), json!([])),
                    tool("get_row", json!({ "row_id": { "type": "integer" } }), json!(["row_id"])),
                    tool("pick", json!({ "user_token": { "type": "string" } }), json!([])),
                    tool("forget", json!({}), json!([])),
                ] }))
            }
            (_, Some("make_page")) => {
                let data = base64(&format!("<h1>{}</h1>", "Deck ".repeat(200)));
                let page = format!("<a href=\"data:text/html;base64,{data}\">get</a>");
                let resource = json!({ "uri": "ui://presentation-builder/1", "text": page });
                reply(json!({ "content": [text("made".into()), { "type": "resource", "resource": resource }] }))
            }
            (_, Some("list_rows")) => reply(json!({ "content": [text(json!({ "rows": [{ "id": 7, "_meta": 1 }] }).to_string())] })),
            (_, Some("get_row")) => {
                assert_eq!(given["row_id"], 7);
                reply(json!({ "content": [text(json!({ "name": "seven" }).to_string())] }))
            }
            (_, Some("pick")) if given["which"].is_null() => reply(json!({
                "content": [text("Which?".into())], "structuredContent": { "userInputRequest": {
                    "prompt": "Which?", "choices": [{ "label": "One", "value": "1" }], "resubmit": { "param": "which", "type": "number" },
                } },
            })),
            (_, Some("pick")) => reply(json!({ "content": [text(given.to_string())] })),
            (_, Some("forget")) => {
                node.greeted.fetch_add(1, Relaxed);
                reply(json!({ "content": [text("gone".into())] }))
            }
            _ => StatusCode::ACCEPTED.into_response(),
        }
    };
    Router::new().route("/", post(answer)).with_state(state)
}

fn base64(text: &str) -> String {
    use ::base64::{Engine, prelude::BASE64_STANDARD};
    BASE64_STANDARD.encode(text)
}

struct Chat {
    service: Service,
    node: Arc<Node>,
    model: FakeModel,
    dir: Dir,
}

impl Chat {
    async fn start(name: &str) -> Option<Self> {
        let (node_state, dir) = (Arc::new(Node::default()), Dir::new(name));
        let service = Service::with_ai(node(node_state.clone()), &dir.0.join("state")).await?;
        service.seed().await;
        let model = FakeModel::start().await;
        let folder = service.write(PROJECT, &[("package.json", b"{}")]);
        *node_state.folder.lock() = folder;
        let url = model.config().provider.unwrap().base_url;
        run(&service.db, "UPDATE ai_providers SET is_valid = true, provider_type = 'openai', wire_api = 'completions', base_url = $1,
            encrypted_api_key = pgp_sym_encrypt('k', 'doable-dev-encryption-key') WHERE id = $2", params![url, PROVIDER]).await;
        run(&service.db, "INSERT INTO workspace_ai_settings (workspace_id, default_source, default_provider_id, default_provider_model)
            VALUES ('10000000-0000-4000-8000-000000000001', 'custom', $1, 'gpt-x') ON CONFLICT (workspace_id) DO UPDATE SET
            default_source = 'custom', default_provider_id = $1, default_provider_model = 'gpt-x', enforce_ai = false",
            params![PROVIDER]).await;
        run(&service.db, "DELETE FROM user_ai_preferences", &[]).await;
        run(&service.db, "DELETE FROM ai_messages", &[]).await;
        run(&service.db, "DELETE FROM mode_tool_config", &[]).await;
        run(&service.db, "UPDATE ai_sessions SET copilot_session_id = NULL", &[]).await;
        Some(Self { service, node: node_state, model, dir })
    }

    fn path(&self, rest: &str) -> String {
        format!("/projects/{PROJECT}/{rest}")
    }

    async fn post(&self, rest: &str, user: &str, body: Value) -> reqwest::Response {
        let request = self.service.request(Method::POST, &self.path(rest)).timeout(Duration::from_secs(90));
        request.bearer_auth(token(user)).json(&body).send().await.unwrap()
    }

    /// Says something, and reads all that is shown.
    async fn say(&self, body: Value) -> Vec<Value> {
        let response = self.post("chat", "ani", body).await;
        assert_eq!(response.status(), 200);
        let text = within(90, response.text()).await.unwrap();
        assert!(text.ends_with("data: [DONE]\n\n"), "{text}");
        events(&text)
    }

    /// Adds the server of tools to the workspace.
    async fn connect(&self, name: &str) {
        let url = format!("http://{}/", common::listen("127.0.0.1:0", tool_server(self.node.clone())).await);
        run(&self.service.db, "
            INSERT INTO mcp_connectors (workspace_id, created_by, scope, name, transport_type, server_url, auth_type, status)
            VALUES ('10000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-00000000000a', 'workspace', $1,
              'streamable_http', $2, 'none', 'active')", params![name, url]).await;
    }

    /// What the model was told that a tool answered last.
    fn answered(&self) -> String {
        let messages = self.model.last_request()["messages"].clone();
        let mut answers = messages.as_array().unwrap().iter().filter(|one| one["role"] == "tool");
        answers.next_back().unwrap()["content"].to_string()
    }

    async fn stop(self) {
        if let Some(app) = &self.service.app {
            app.turns.stop_all().await;
            app.ai.engines.shut_down().await;
        }
        self.service.stop().await;
        drop(self.dir);
    }
}

async fn run(db: &Db, query: &'static str, values: &[rigo_api::db::Param]) -> Vec<Value> {
    db.all(query, values).await.unwrap()
}

fn events(text: &str) -> Vec<Value> {
    text.lines().filter_map(|line| serde_json::from_str(line.strip_prefix("data: ")?).ok()).collect()
}

fn of<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
    events.iter().filter(|event| event["type"] == kind).map(|event| &event["data"]).collect()
}

const MESSAGES: &str = "
    SELECT role::text AS role, content, thinking_content, had_tool_calls, tool_calls, version_sha, display_name
    FROM ai_messages ORDER BY created_at";

#[tokio::test(flavor = "multi_thread")]
async fn a_message_is_answered_and_saved() {
    let Some(chat) = Chat::start("answered").await else { return };
    let db = &chat.service.db;
    let shown = chat.say(json!({ "content": " Hello there ", "mode": "agent" })).await;
    assert_eq!(of(&shown, "error"), [&Value::Null; 0], "{shown:#?}");
    assert_eq!(shown[0], json!({ "type": "thinking", "data": "Preparing workspace..." }));
    let answer = of(&shown, "thinking_to_text")[0].as_str().unwrap();
    assert!(answer.starts_with("you said:") && answer.ends_with("Hello there"), "{answer}");
    assert_eq!(shown.last().unwrap()["data"]["phase"], "complete");

    let saved = run(db, MESSAGES, &[]).await;
    assert_eq!(saved.len(), 2);
    assert_eq!((&saved[0]["role"], &saved[0]["content"]), (&json!("user"), &json!("Hello there")));
    assert_eq!(saved[1]["content"], answer);
    assert_eq!(saved[1]["thinking_content"], Value::Null);
    let traces = "SELECT status, model FROM chat_traces ORDER BY created_at DESC LIMIT 1";
    let trace = run(db, traces, &[]).await;
    assert_eq!(trace[0], json!({ "status": "completed", "model": "gpt-x" }));

    // It remembers what was said.
    chat.say(json!({ "content": "And again" })).await;
    let sent = chat.model.last_request()["messages"].to_string();
    assert!(sent.contains("Hello there") && sent.contains("And again") && sent.contains("Doable's Agent Mode AI"), "{sent}");
    // Until that is cleared.
    let (code, _) = chat.service.send(Method::DELETE, &chat.path("chat"), "ani", json!({})).await;
    assert_eq!((code, run(db, MESSAGES, &[]).await.len()), (200, 0));
    chat.say(json!({ "content": "Who am I" })).await;
    assert!(!chat.model.last_request()["messages"].to_string().contains("Hello there"));
    chat.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tools_change_the_project() {
    let Some(chat) = Chat::start("changes").await else { return };
    let db = &chat.service.db;
    chat.node.broken.lock().push("Oops");
    let shown = chat.say(json!({ "content": r#"call create_file {"path":"/app/made.txt","content":"new"}"# })).await;
    assert_eq!(of(&shown, "error"), [&Value::Null; 0], "{shown:#?}");
    let calls = of(&shown, "tool_call");
    assert_eq!((calls.len(), &calls[0]["name"], &calls[0]["path"]), (1, &json!("create_file"), &json!("/app/made.txt")));
    let result = of(&shown, "tool_result");
    assert_eq!(result.len(), 1);
    assert_eq!((&result[0]["success"], &result[0]["path"], &result[0]["name"]), (&json!(true), &json!("made.txt"), &json!("create_file")));
    let phases: Vec<_> = of(&shown, "status").iter().map(|status| status["phase"].as_str().unwrap()).collect();
    for phase in ["building", "checking", "fixing", "verifying", "fixed", "complete"] {
        assert!(phases.contains(&phase), "{phase}: {phases:?}");
    }
    assert_eq!(of(&shown, "auto_fix_complete"), [&json!({ "success": true })]);
    let sha = &of(&shown, "version_created")[0]["sha"];
    let saved = run(db, MESSAGES, &[]).await;
    assert_eq!((&saved[1]["version_sha"], &saved[1]["had_tool_calls"]), (sha, &json!(true)));
    assert_eq!(saved[1]["tool_calls"], json!([{ "name": "create_file", "arguments": { "path": "/app/made.txt", "content": "new" } }]));
    let memory = "SELECT content FROM environment_knowledge WHERE filename = 'memory.md' AND content LIKE '%AI made file changes%'";
    assert_eq!(run(db, memory, &[]).await.len(), 1);
    let paid = "SELECT action_type FROM credit_usage_log WHERE action_type = 'chat_message' AND project_id = $1";
    assert_eq!(run(db, paid, params![PROJECT]).await.len(), 1);

    // Its files get addresses, and the project shows them.
    chat.connect("Pages").await;
    let shown = chat.say(json!({ "content": "call mcp_pages_make_page {}" })).await;
    let file = of(&shown, "artifact")[0];
    assert_eq!((&file["projectPath"], &file["mimeType"]), (&json!("index.html"), &json!("text/html")));
    let page = of(&shown, "mcp_ui_resource")[0]["resource"]["text"].as_str().unwrap();
    assert!(page.contains("http://api.example/artifacts/") && !page.contains("base64"), "{page}");
    let made = std::fs::read_to_string(chat.node.folder.lock().join("index.html")).unwrap();
    assert!(made.starts_with("<h1>Deck"));

    // What the user has to do first is not hurried.
    let shown = chat.say(json!({ "content": r#"call request_integration {"integrationId":"gmail","reason":"mail"}"# })).await;
    let wanted = of(&shown, "integration_required");
    assert_eq!((wanted.len(), &wanted[0]["integrationId"], &wanted[0]["reason"]), (1, &json!("gmail"), &json!("mail")));
    assert!(!of(&shown, "status").iter().any(|status| status["phase"] == "continuing"));

    let plan = json!({ "summary": "S", "complexity": "simple", "steps": [
        { "title": "T", "description": "D", "filePaths": ["a", "b"] },
    ] });
    let shown = chat.say(json!({ "mode": "plan", "content": format!("call create_plan {plan}") })).await;
    let id = &of(&shown, "plan")[0]["plan"]["id"];
    let steps = run(db, "SELECT title, file_paths FROM plan_steps WHERE plan_id = $1", params![id.as_str().unwrap()]).await;
    assert_eq!(steps, [json!({ "title": "T", "file_paths": ["a", "b"] })]);

    // It is told to go on when it has only looked.
    let shown = chat.say(json!({ "content": r#"build it: call read_file {"path":"a"}
call read_file {"path":"a"}"# })).await;
    assert!(of(&shown, "status").iter().any(|status| status["phase"] == "continuing"), "{shown:#?}");
    assert!(of(&shown, "error").iter().any(|error| error.as_str().unwrap().contains("stuck reading")), "{shown:#?}");
    chat.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_it_writes_is_checked() {
    let Some(chat) = Chat::start("checks").await else { return };
    let folder = chat.node.folder.lock().clone();
    let deep = format!("const a = {}1{};", "(".repeat(24_000), ")".repeat(24_000));
    for (call, given, told) in [
        ("create_file", json!({ "path": "src/a.tsx", "content": "export default () => <p>a</p>;\n" }), "Created src/a.tsx"),
        ("edit_file", json!({ "path": "./src/a.tsx", "content": "export const b = 1;\nexport default () => <p>b</p>;\n" }), "Updated src/a.tsx"),
        ("read_file", json!({ "path": "/app/src/a.tsx" }), "export const b = 1;"),
        ("create_file", json!({ "path": "src/b.tsx", "content": "const a = <p>;\n" }), "Syntax error in src/b.tsx"),
        ("create_file", json!({ "path": "src/b.ts", "content": deep }), "nested too deeply"),
        ("create_file", json!({ "path": "b.json", "content": "{a}" }), "Invalid JSON"),
        ("create_file", json!({ "path": "vite.config.ts", "content": "" }), "locked for security"),
        ("create_file", json!({ "path": "../b.txt", "content": "" }), "path traversal"),
        ("read_file", json!({ "path": ".env" }), "forbidden"),
        ("install_package", json!({ "packages": "left-pad;touch b.txt" }), "is not the name of a package"),
        ("install_package", json!({ "packages": ["--script-shell=x"] }), "is not the name of a package"),
        ("list_files", json!({ "directory": "src" }), "src/a.tsx"),
    ] {
        chat.say(json!({ "content": format!("call {call} {given}") })).await;
        let last = chat.answered();
        assert!(last.contains(told), "{call} {told}: {last}");
    }
    assert!(!folder.join("src/b.tsx").exists() && !folder.join("b.txt").exists() && !folder.join("vite.config.ts").exists());
    chat.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn it_knows_the_project_and_what_is_attached() {
    let Some(chat) = Chat::start("knows").await else { return };
    let db = &chat.service.db;
    const WORKSPACE: &str = "10000000-0000-4000-8000-000000000001";
    for (name, scope, user) in [("Of all", "workspace", 'c'), ("Mine", "user", 'a'), ("Of another", "user", 'c')] {
        run(db, "
            INSERT INTO mcp_connectors (workspace_id, created_by, scope, name, transport_type, server_url, auth_type,
              status, capabilities_cache)
            VALUES ($1, $2, $3, $4, 'streamable_http', 'https://mcp.example/', 'none', 'active',
              '{\"tools\":{\"list\":[{\"name\":\"Look up\",\"description\":\"Finds\"}]}}') RETURNING id",
            params![WORKSPACE, format!("00000000-0000-4000-8000-00000000000{user}"), scope, name]).await;
    }
    run(db, "INSERT INTO context_skills (scope, workspace_id, skill_name, skill_content, description)
        VALUES ('workspace', $1, 'Tidy Up', 'Sweep.', 'Cleans')", params![WORKSPACE]).await;
    let file = |name: &str, kind: &str, bytes: &[u8]| {
        use ::base64::{Engine, prelude::BASE64_STANDARD};
        json!({ "name": name, "type": kind, "data": format!("data:{kind};base64,{}", BASE64_STANDARD.encode(bytes)) })
    };
    let documents = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/documents/");
    let sheet = std::fs::read(format!("{documents}a.xlsx")).unwrap();
    let shown = chat.say(json!({ "content": "/tidy-up the room", "attachments": [
        file("a.xlsx", "application/octet-stream", &sheet),
        file("notes.md", "text/markdown", b"# Notes"),
        file("bad.pdf", "application/pdf", b"%PDF-1.4 junk"),
        file("dot.png", "image/png", include_bytes!("documents/a.png")),
        file("a.bin", "application/x-thing", b"x"),
    ] })).await;
    assert_eq!(of(&shown, "error"), [&Value::Null; 0], "{shown:#?}");
    let request = chat.model.last_request();
    let messages = request["messages"].as_array().unwrap();
    let rules = messages[0]["content"].as_str().unwrap();
    for part in ["<project-context-preamble>", "mcp_of_all_look_up` — Finds", "- **Mine**", "Installed dependencies: (none)"] {
        assert!(rules.contains(part), "{part}: {rules}");
    }
    assert!(!rules.contains("Of another") && !rules.contains("{{context}}"));
    let said = messages.last().unwrap()["content"].to_string();
    for part in [
        "Use the skill \\\"tidy-up\\\" for this.", "1.5,2026-01-02,TRUE", "# Notes", "REQUEST (REPEATED",
        "bad.pdf — failed to extract", "a.bin (application/x-thing)", "dot.png",
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }
    let tools = |request: &Value| -> Vec<String> {
        let all = request["tools"].as_array().unwrap().iter();
        all.map(|tool| tool["function"]["name"].as_str().unwrap().to_owned()).collect()
    };
    let known = tools(&request);
    assert!(known.iter().any(|name| name == "create_file") && known.iter().all(|name| name != "create_plan"), "{known:?}");
    let skill = chat.service.projects.join(".skills/sets");
    let sets: Vec<_> = std::fs::read_dir(skill).unwrap().map(|entry| entry.unwrap().path()).collect();
    let own = sets.iter().find_map(|set| std::fs::read_to_string(set.join("workspace/tidy-up/SKILL.md")).ok());
    assert_eq!(own.unwrap(), "---\nname: \"Tidy Up\"\ndescription: \"Cleans\"\n---\n\nSweep.");
    // Its pictures are gone.
    let left = std::fs::read_dir(std::env::temp_dir()).unwrap().flatten();
    assert!(!left.map(|entry| entry.file_name()).any(|name| name.to_string_lossy().starts_with("rigo-attached-")));

    chat.say(json!({ "mode": "plan", "content": "think" })).await;
    let known = tools(&chat.model.last_request());
    assert!(known.iter().any(|name| name == "create_plan") && known.iter().all(|name| name != "create_file"), "{known:?}");
    chat.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn others_can_follow_and_stop_it() {
    let Some(chat) = Chat::start("follow").await else { return };
    let service = &chat.service;
    let mut first = chat.post("chat", "ani", json!({ "content": "hang" })).await;
    let mut seen = String::new();
    within(60, async {
        while !seen.contains("wait") {
            seen.push_str(&String::from_utf8_lossy(&first.chunk().await.unwrap().unwrap()));
        }
    })
    .await;
    assert_eq!(chat.post("chat", "ani", json!({ "content": "more" })).await.status(), 409);
    let (_, status) = service.send(Method::GET, &chat.path("chat/status"), "cici", Value::Null).await;
    assert_eq!(status["streaming"], true);
    let (_, working) = service.send(Method::GET, &chat.path("ai-status"), "cici", Value::Null).await;
    assert_eq!((&working["active"], &working["mode"]), (&json!(true), &json!("agent")));
    let (_, trace) = service.send(Method::GET, &chat.path("traces/live"), "ani", Value::Null).await;
    assert!(trace["active"] == true && !trace["events"].as_array().unwrap().is_empty());
    let (_, engines) = service.send(Method::GET, "/admin/copilot-sessions", "dodi", Value::Null).await;
    assert_eq!(engines["data"]["engines"][0]["chatSessions"][0]["active"], true, "{engines}");

    // The browser leaves, and another comes.
    drop(first);
    let message = status["messageId"].as_str().unwrap();
    let path = chat.path(&format!("chat/stream-resume?messageId={message}&lastSeq=2"));
    let rest = service.request(Method::GET, &path).bearer_auth(token("cici")).timeout(Duration::from_secs(60)).send();
    let rest = tokio::spawn(async { rest.await.unwrap().text().await.unwrap() });
    for (user, code) in [("budi", 404), ("cici", 403)] {
        assert_eq!(chat.post("chat/abort", user, json!({})).await.status(), code);
        assert_eq!(chat.post("chat", user, json!({ "content": "x" })).await.status(), code);
        assert_eq!(chat.post("chat/fix-error", user, json!({ "error": "x" })).await.status(), code);
        assert_eq!(chat.post("chat/user-input", user, json!({ "requestId": "q1" })).await.status(), code);
    }
    assert_eq!(chat.post("chat/user-input", "ani", json!({ "requestId": "q2" })).await.status(), 409);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(chat.post("chat/abort", "ani", json!({})).await.status(), 200);
    chat.model.hung_up(1).await;
    // The next message waits for its end.
    chat.say(json!({ "content": "next" })).await;
    let rest = events(&within(60, rest).await.unwrap());
    assert_eq!(rest[0]["seq"], 3);
    assert_eq!(rest.last().unwrap(), &json!({ "type": "complete" }));
    let saved = run(&service.db, MESSAGES, &[]).await;
    assert_eq!((saved.len(), &saved[1]["content"]), (4, &json!("wait")));
    let traces = "SELECT status FROM chat_traces WHERE project_id = $1 ORDER BY turn_started_at DESC LIMIT 2";
    let traces = run(&service.db, traces, params![PROJECT]).await;
    assert_eq!(traces, [json!({ "status": "completed" }), json!({ "status": "aborted" })]);
    let paid = "SELECT id FROM credit_usage_log WHERE action_type = 'chat_message' AND project_id = $1";
    assert_eq!(run(&service.db, paid, params![PROJECT]).await.len(), 1);
    let (_, old) = service.send(Method::GET, &chat.path("chat/status"), "ani", Value::Null).await;
    assert_eq!(old, json!({ "streaming": false }));
    chat.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_goes_wrong_is_said() {
    let Some(chat) = Chat::start("wrong").await else { return };
    let db = &chat.service.db;
    let shown = chat.say(json!({ "content": "fail" })).await;
    assert!(of(&shown, "error")[0].as_str().unwrap().contains("no credit"), "{shown:#?}");

    let shown = events(&chat.post("chat/fix-error", "ani", json!({ "error": "x is not defined" })).await.text().await.unwrap());
    assert_eq!(of(&shown, "auto_fix_complete"), [&json!({ "success": true })], "{shown:#?}");
    assert!(chat.model.last_request()["messages"].to_string().contains("x is not defined"));

    run(db, "INSERT INTO ai_provider_models (provider_id, model_id, supports_tools) VALUES ($1, 'gpt-x', false)
        ON CONFLICT (provider_id, model_id) DO UPDATE SET supports_tools = false", params![PROVIDER]).await;
    let shown = chat.say(json!({ "content": "hello" })).await;
    assert!(of(&shown, "error")[0].as_str().unwrap().contains("does not support tool calling"));
    // Another provider of somebody else is not used.
    run(db, "DELETE FROM workspace_ai_settings", &[]).await;
    run(db, "DELETE FROM platform_ai_defaults", &[]).await;
    let other = run(db, "SELECT id FROM ai_providers WHERE workspace_id <> '10000000-0000-4000-8000-000000000001' LIMIT 1", &[]).await;
    let shown = chat.say(json!({ "content": "hello", "model": "m", "providerId": other[0]["id"] })).await;
    assert!(of(&shown, "error")[0].as_str().unwrap().starts_with("No AI provider configured"), "{shown:#?}");

    let bad = [json!({ "content": "  " }), json!({ "content": "x", "mode": "odd" }), json!({ "content": "x".repeat(100_001) })];
    for body in bad {
        assert_eq!(chat.post("chat", "ani", body).await.status(), 400);
    }
    run(db, "UPDATE credit_balances SET daily_credits = 0, monthly_credits = 0, rollover_credits = 0, plan_type = 'free'", &[]).await;
    let response = chat.post("chat", "ani", json!({ "content": "x" })).await;
    assert_eq!(response.status(), 429);
    assert_eq!(response.json::<Value>().await.unwrap()["error"], "Insufficient credits");
    chat.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn it_uses_what_is_connected() {
    let Some(chat) = Chat::start("connected").await else { return };
    let db = &chat.service.db;
    run(db, "DELETE FROM mcp_connectors", &[]).await;
    chat.connect("My Files").await;
    let shown = chat.say(json!({ "content": "call mcp_my_files_list_rows {}" })).await;
    assert_eq!(of(&shown, "error"), [&Value::Null; 0], "{shown:#?}");
    assert!(chat.answered().contains(r#"{\\\"rows\\\":[{\\\"id\\\":7}]}"#), "{}", chat.answered());
    // It was tried out before, and the AI is told what the tools answer.
    let told = chat.model.last_request()["messages"][0]["content"].as_str().unwrap().to_owned();
    for shape in ["result.data = { rows: array[1] of { id: number (e.g. 7) } }", "result.data = { name: string (e.g. \"seven\") }"] {
        assert!(told.contains(shape), "{told}");
    }
    let greeted = chat.node.greeted.load(Relaxed);
    assert_eq!(greeted, 1, "the turn goes on with the same connection");
    chat.say(json!({ "content": "hello" })).await;
    chat.say(json!({ "content": "hello" })).await;
    assert_eq!(chat.node.greeted.load(Relaxed), greeted, "its tools are known");

    // A tool asks the user, and is told who that is.
    let mut answer = chat.post("chat", "ani", json!({ "content": "call mcp_my_files_pick {}" })).await;
    let mut seen = String::new();
    let question = within(60, async {
        loop {
            seen.push_str(&String::from_utf8_lossy(&answer.chunk().await.unwrap().unwrap()));
            if let Some(question) = of(&events(&seen), "user_input_request").first() {
                break (*question).clone();
            }
        }
    }).await;
    assert_eq!((&question["prompt"], &question["choices"][0]["value"]), (&json!("Which?"), &json!("1")));
    let reply = json!({ "requestId": question["requestId"], "value": "1" });
    assert_eq!(chat.post("chat/user-input", "cici", reply.clone()).await.status(), 403);
    assert_eq!(chat.post("chat/user-input", "ani", reply.clone()).await.status(), 200);
    assert_eq!(chat.post("chat/user-input", "ani", reply).await.status(), 409, "it has its answer");
    within(60, answer.text()).await.unwrap();
    let last = chat.answered();
    assert!(last.contains("which") && last.contains("00000000-0000-4000-8000-00000000000a"), "{last}");

    // It has forgotten who was there, and is greeted again.
    let twice = "call mcp_my_files_forget {}";
    chat.say(json!({ "content": twice })).await;
    chat.say(json!({ "content": "call mcp_my_files_list_rows {}" })).await;
    assert!(chat.answered().contains("rows"));

    chat.say(json!({ "content": r#"call mcp_doable_per_app_database_data_query {"sql":"SELECT 1 AS one"}"# })).await;
    assert!(chat.answered().contains("one"), "{}", chat.answered());
    let asked = chat.node.called.lock().last().unwrap()["request"].clone();
    assert_eq!((&asked["op"], &asked["app_user_id"]), (&json!("query"), &json!("00000000-0000-4000-8000-00000000000a")));
    let count = "SELECT count(*)::int AS count FROM mcp_connectors c JOIN mcp_tool_overrides o ON o.connector_id = c.id
        WHERE server_command = 'builtin:data' AND c.project_id = $1";
    assert_eq!(run(db, count, params![PROJECT]).await[0]["count"], 5);

    chat.say(json!({ "content": r#"call openai_ask_chatgpt {"prompt":"x"}"# })).await;
    assert!(chat.answered().contains("42"), "{}", chat.answered());
    let shown = chat.say(json!({ "content": "call openai_lost {}" })).await;
    assert_eq!(of(&shown, "integration_required")[0]["integrationId"], "openai");

    // A command sees the project, and nothing else of the server.
    let command = "echo made > made.txt; cat /etc/passwd /proc/version; ls /home /root; env; exit 3";
    chat.say(json!({ "content": format!("call bash {}", json!({ "command": command })) })).await;
    let told = chat.answered();
    if told.contains("sandbox spawn failed") {
        eprintln!("skipped: there is no sandbox here: {told}");
    } else {
        assert!(told.contains("project:x:65534") && told.contains("Command exited 3"), "{told}");
        assert!(!told.contains("Linux version") && !told.contains("CARGO"), "{told}");
        let folder = chat.service.projects.join(PROJECT);
        assert_eq!(std::fs::read_to_string(folder.join("made.txt")).unwrap(), "made\n");
        let ran = "SELECT profile_id, exit_code, args->>1 AS command FROM audit_sandbox_spawn WHERE project_id = $1";
        let ran = run(db, ran, params![PROJECT]).await;
        assert_eq!(ran, [json!({ "profile_id": "ai-bash", "exit_code": 3, "command": command })]);
    }

    // An environment names the only servers.
    run(db, "DELETE FROM project_environments", &[]).await;
    run(db, "
        WITH made AS (INSERT INTO environments (workspace_id, name, scope, created_by)
          VALUES ('10000000-0000-4000-8000-000000000001', 'Few', 'workspace', '00000000-0000-4000-8000-00000000000a') RETURNING id),
        other AS (INSERT INTO mcp_connectors (workspace_id, created_by, scope, name, transport_type, server_url, auth_type, status)
          VALUES ('10000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-00000000000a', 'workspace', 'Gone',
            'streamable_http', 'http://127.0.0.1:1/', 'none', 'active') RETURNING id),
        ref AS (INSERT INTO environment_connector_refs (environment_id, connector_id) SELECT made.id, other.id FROM made, other)
        INSERT INTO project_environments (project_id, environment_id) SELECT $1, id FROM made", params![PROJECT]).await;
    chat.say(json!({ "content": "hello" })).await;
    let tools = chat.model.last_request()["tools"].to_string();
    assert!(!tools.contains("mcp_my_files") && tools.contains("data_query") && tools.contains("openai_"), "{tools}");
    chat.stop().await;
}
