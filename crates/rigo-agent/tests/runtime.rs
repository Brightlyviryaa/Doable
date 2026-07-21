//! Sessions on the real Copilot runtime, with a stand-in for the model.

mod support;

use std::{fs, process::Command, sync::Arc, time::Duration};

use parking_lot::Mutex;
use rigo_agent::{
    Error, Mode, Policy, SessionConfig, Tool, ToolInvocation, ToolProgress, ToolResult,
    limits::MAX_SESSIONS, tool::ToolHandler,
};
use serde_json::{Value, json};
use support::*;

#[derive(Default)]
struct Log(Mutex<Vec<String>>);

impl ToolProgress for Log {
    fn started(&self, tool: &str, args: &Value) {
        self.0.lock().push(format!("start {tool} {args}"));
    }

    fn ended(&self, tool: &str, _: &Value, result: &Value) {
        self.0.lock().push(format!("end {tool} {}", result["resultType"].as_str().unwrap()));
    }
}

/// Answers with the arguments it was called with.
struct Echo;

#[async_trait::async_trait]
impl ToolHandler for Echo {
    async fn call(&self, call: ToolInvocation) -> Result<ToolResult, copilot_sdk::Error> {
        Ok(ToolResult::Text(format!("ran {}", call.arguments)))
    }
}

fn app_tool(name: &str) -> Tool {
    let parameters = json!({ "type": "object", "properties": { "command": { "type": "string" } } });
    let mut tool = Tool::new(name)
        .with_description("A tool of the app")
        .with_parameters(parameters)
        .with_handler(Arc::new(Echo));
    tool.overrides_built_in_tool = name == "bash";
    tool
}

#[tokio::test(flavor = "multi_thread")]
async fn answers_arrive_as_they_are_written() {
    let (model, dir) = (FakeModel::start().await, Dir::new("answers"));
    let engine = dir.engine().await;
    let config = SessionConfig {
        system_prompt: Some("Be brief.".into()),
        ..model.config()
    };
    let session = engine.create_session(config).await.unwrap();
    let events = read(session.send("hello", vec![]).await.unwrap()).await;
    let pieces = events.iter().filter(|event| event.kind == "assistant.message_delta").count();
    assert_eq!(pieces, 2);
    let answer = find(&events, "assistant.message").text("content");
    assert!(answer.starts_with("you said: ") && answer.ends_with("hello"), "{answer}");
    assert_eq!(events.last().unwrap().kind, "session.idle");

    let request = model.last_request();
    assert_eq!(request["model"], "vendor/Test-1.5");
    assert_eq!(request["messages"][0], json!({ "role": "system", "content": "Be brief." }));
    // Without a sandbox there is nothing to use.
    assert_eq!(model.tools(), [""; 0]);

    let answer = session.ask("again", Duration::from_secs(20)).await.unwrap();
    assert!(answer.ends_with("again"), "{answer}");
    let history = session.history().await.unwrap();
    assert_eq!(history.iter().filter(|event| event.kind == "user.message").count(), 2);
    engine.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tools_stay_in_the_project() {
    let (model, dir) = (FakeModel::start().await, Dir::new("tools"));
    let engine = dir.engine().await;
    let log = Arc::new(Log::default());
    let mut policy = Policy::default();
    policy.custom_tools_enabled = true;
    let config = SessionConfig {
        directory: Some(dir.project()),
        sandbox: Some(sandbox(&dir.project(), policy)),
        tools: vec![app_tool("bash"), app_tool("deploy")],
        progress: Some(log.clone()),
        app_db: true,
        ..model.config()
    };
    let session = engine.create_session(config).await.unwrap();
    let outside = dir.path("outside.txt");
    let secret = json!({ "path": outside }).to_string();
    fs::write(&outside, "secret").unwrap();
    let store = "localStorage.setItem('a', JSON.stringify(b))";
    for (call, success, text) in [
        (r#"create {"path":"/app/src/a.txt","file_text":"hi"}"#.into(), true, "a.txt"),
        (r#"view {"path":"src/a.txt"}"#.into(), true, "hi"),
        (format!("view {secret}"), false, "outside your allowed directories"),
        (json!({ "path": dir.path("new.txt"), "file_text": "x" }).to_string(), false, "outside your project"),
        (json!({ "path": "b.ts", "file_text": store }).to_string(), false, "SERVER-SIDE database"),
        (r#"bash {"command":"ls /"}"#.into(), true, r#"ran {"command":"ls /"}"#),
        (r#"bash {"command":"cat > a"}"#.into(), false, "Do NOT use bash/cat"),
        (r#"deploy {}"#.into(), true, "ran {}"),
        (r#"read_bash {}"#.into(), false, "does not exist"),
    ] {
        let call = if call.starts_with('{') { format!("create {call}") } else { call };
        fs::create_dir_all(dir.path("project/src")).unwrap();
        let events = read(session.send(&format!("call {call}"), vec![]).await.unwrap()).await;
        let done = &find(&events, "tool.execution_complete").data;
        assert_eq!(done["success"], success, "{call}: {done}");
        assert!(done.to_string().replace("\\\"", "\"").contains(text), "{call}: {done}");
    }
    assert_eq!(fs::read_to_string(dir.path("project/src/a.txt")).unwrap(), "hi");
    assert!(!fs::exists(dir.path("new.txt")).unwrap());
    let expected = [
        "bash", "create", "deploy", "edit", "glob", "grep", "list_agents", "read_agent", "task",
        "view", "web_fetch", "write_agent",
    ];
    assert_eq!(model.tools(), expected);
    let log = log.0.lock();
    let path = dir.path("project/src/a.txt");
    assert_eq!(log[0], format!("start create {}", json!({ "path": path, "file_text": "hi" })));
    assert_eq!(log[1], "end create success");
    engine.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn planning_changes_nothing() {
    let (model, dir) = (FakeModel::start().await, Dir::new("plan"));
    let engine = dir.engine().await;
    let config = SessionConfig {
        directory: Some(dir.project()),
        sandbox: Some(sandbox(&dir.project(), Policy::default())),
        ..model.config()
    };
    let session = engine.create_session(config).await.unwrap();
    let create = r#"call create {"path":"a.txt","file_text":"hi"}"#;
    session.set_mode(Mode::Plan).await.unwrap();
    let events = read(session.send(create, vec![]).await.unwrap()).await;
    assert_eq!(find(&events, "tool.execution_complete").data["success"], false);
    let plan = json!({ "summary": "do it", "actions": ["interactive"], "recommendedAction": "interactive" });
    let events = read(session.send(&format!("call exit_plan_mode {plan}"), vec![]).await.unwrap()).await;
    assert_eq!(find(&events, "exit_plan_mode.requested").data["summary"], "do it");
    assert_eq!(find(&events, "tool.execution_complete").data["success"], true);
    // Handing over the plan is not yet leave to carry it out.
    let events = read(session.send(create, vec![]).await.unwrap()).await;
    assert_eq!(find(&events, "tool.execution_complete").data["success"], false);
    assert!(!fs::exists(dir.path("project/a.txt")).unwrap());
    session.set_mode(Mode::Interactive).await.unwrap();
    read(session.send(create, vec![]).await.unwrap()).await;
    assert!(fs::exists(dir.path("project/a.txt")).unwrap());
    engine.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_a_turn_stops_the_model() {
    let (model, dir) = (FakeModel::start().await, Dir::new("abort"));
    let engine = dir.engine().await;
    let session = engine.create_session(model.config()).await.unwrap();
    for round in 0..20 {
        let mut turn = session.send("hang", vec![]).await.unwrap();
        read_start(&mut turn).await;
        if round % 2 == 0 {
            session.abort().await;
            let end = read(turn).await;
            assert_eq!(end.last().unwrap().text("reason"), "aborted");
        } else {
            drop(turn);
        }
        // The next message is not cut short by the end of the last one.
        let answer = session.ask(&format!("round {round}"), Duration::from_secs(20)).await.unwrap();
        assert!(answer.ends_with(&format!("round {round}")), "{answer:?}");
        model.hung_up(round + 1).await;
    }
    let late = session.ask("hang", Duration::from_millis(500)).await;
    assert!(matches!(late, Err(Error::Timeout(_))), "{late:?}");
    model.hung_up(21).await;
    engine.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn errors_end_the_turn_and_not_the_session() {
    let (model, dir) = (FakeModel::start().await, Dir::new("errors"));
    let engine = dir.engine().await;
    let session = engine.create_session(model.config()).await.unwrap();
    for _ in 0..3 {
        let events = read(session.send("fail", vec![]).await.unwrap()).await;
        let last = events.last().unwrap();
        assert_eq!(last.kind, "session.error");
        assert!(last.text("message").contains("no credit"), "{}", last.data);
        let answer = session.ask("hello", Duration::from_secs(20)).await.unwrap();
        assert!(answer.ends_with("hello"), "{answer:?}");
    }
    engine.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sessions_outlive_the_runtime_until_deleted() {
    let (model, dir) = (FakeModel::start().await, Dir::new("resume"));
    let engine = dir.engine().await;
    let session = engine.create_session(model.config()).await.unwrap();
    let id = session.id().to_owned();
    session.ask("remember me", Duration::from_secs(20)).await.unwrap();
    let process = engine.process_id().unwrap();
    let mut turn = session.send("hang", vec![]).await.unwrap();
    read_start(&mut turn).await;
    engine.stop().await;
    assert_eq!(read(turn).await.last().unwrap().text("message"), "AI engine stopped");
    gone(process).await;
    assert!(engine.create_session(model.config()).await.is_err());

    let engine = dir.engine().await;
    assert!(matches!(engine.session(&id), Err(Error::NotFound(_))));
    for _ in 0..2 {
        let session = engine.resume_session(&id, model.config()).await.unwrap();
        assert_eq!(session.id(), id);
        session.ask("hello", Duration::from_secs(20)).await.unwrap();
        let messages = model.last_request()["messages"].to_string();
        assert!(messages.contains("remember me"), "{messages}");
        assert_eq!(engine.session_count(), 1);
    }
    engine.delete_session(&id).await.unwrap();
    assert_eq!(engine.session_count(), 0);
    assert!(engine.resume_session(&id, model.config()).await.is_err());
    engine.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn old_sessions_make_room_for_new_ones() {
    let (model, dir) = (FakeModel::start().await, Dir::new("room"));
    let engine = dir.engine().await;
    let first = engine.create_session(model.config()).await.unwrap();
    let mut ids = Vec::new();
    for _ in 1..MAX_SESSIONS + 3 {
        ids.push(engine.create_session(model.config()).await.unwrap().id().to_owned());
    }
    assert_eq!(engine.session_count(), MAX_SESSIONS);
    assert!(engine.session(first.id()).is_ok(), "still in use");
    assert!(engine.session(&ids[0]).is_err() && engine.session(&ids[2]).is_err());
    assert!(engine.session(&ids[3]).is_ok());
    let held: Vec<_> = ids[3..].iter().map(|id| engine.session(id).unwrap()).collect();
    let full = engine.create_session(model.config()).await;
    assert!(matches!(full, Err(Error::Busy)));
    drop(held);
    engine.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dead_runtime_is_noticed() {
    let (model, dir) = (FakeModel::start().await, Dir::new("crash"));
    let engine = dir.engine().await;
    let session = engine.create_session(model.config()).await.unwrap();
    let mut turn = session.send("hang", vec![]).await.unwrap();
    read_start(&mut turn).await;
    assert!(engine.is_alive());
    let process = engine.process_id().unwrap().to_string();
    assert!(Command::new("kill").args(["-9", &process]).status().unwrap().success());
    assert_eq!(within(10, read(turn)).await.last().unwrap().kind, "session.error");
    assert!(!engine.is_alive());
    assert!(session.send("hello", vec![]).await.is_err());
    engine.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reader_that_stops_reading_stops_the_model() {
    let (model, dir) = (FakeModel::start().await, Dir::new("flood"));
    let engine = dir.engine().await;
    let session = engine.create_session(model.config()).await.unwrap();
    let turn = session.send("flood 40000", vec![]).await.unwrap();
    tokio::time::sleep(Duration::from_secs(4)).await;
    let events = read(turn).await;
    assert_eq!(events.len(), 1, "{}", events.len());
    assert!(events[0].text("message").contains("faster than it could be read"));
    let answer = session.ask("hello", Duration::from_secs(20)).await.unwrap();
    assert!(answer.ends_with("hello"), "{answer:?}");
    engine.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_runtime_does_not_see_our_environment() {
    let dir = Dir::new("env");
    let engine = dir.engine().await;
    let process = engine.process_id().unwrap().to_string();
    // Cargo sets variables for this test that the runtime has no use for.
    assert!(std::env::vars().any(|(name, _)| name == "CARGO_MANIFEST_DIR"));
    let shown = Command::new("ps").args(["eww", "-p", &process]).output().unwrap();
    let shown = String::from_utf8_lossy(&shown.stdout).into_owned();
    assert!(shown.contains("COPILOT_HOME="), "{shown}");
    assert!(!shown.contains("CARGO_MANIFEST_DIR="));
    engine.stop().await;
}
