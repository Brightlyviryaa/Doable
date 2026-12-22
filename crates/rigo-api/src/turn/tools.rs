//! The tools that the AI has in a turn. Node runs some of them; what all answer in
//! full is kept here until the event that says that they are done.

use std::{
    collections::HashMap,
    sync::{Arc, Weak},
};

use parking_lot::Mutex;
use rigo_agent::{SdkError, Tool, ToolInvocation, ToolResult, ToolResultExpanded, tool::ToolHandler};
use serde_json::{Value, json};
use tokio::sync::watch;

use super::doing::Doing;
use crate::{App, limits::{MAX_TRACED_EVENTS, TOOL_TIMEOUT}};

/// What a tool answered, by the id of the call: `result` and `resources`.
pub type Results = Arc<Mutex<HashMap<String, Value>>>;

struct Runner {
    doing: Doing,
    /// The runtime has these, which the app has.
    app: Weak<App>,
    turn: String,
    results: Results,
    stop: watch::Receiver<bool>,
}

/// What the AI reads of it.
fn answer(result: &Value) -> (String, bool) {
    if let Some(text) = result["textResultForLlm"].as_str() {
        return (text.to_owned(), !matches!(result["resultType"].as_str(), Some("failure" | "rejected" | "denied")));
    }
    let text = match result {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    (text, true)
}

impl Runner {
    async fn run(&self, call: &ToolInvocation) -> Result<Value, String> {
        let mut stop = self.stop.clone();
        if Doing::has(&call.tool_name) {
            return tokio::select! {
                result = self.doing.run(&call.tool_name, &call.arguments) => Ok(json!({ "result": result })),
                _ = stop.wait_for(|stop| *stop) => Err("The user has stopped this".into()),
            };
        }
        let app = self.app.upgrade().ok_or("The server is stopping")?;
        let body = json!({
            "turn": self.turn, "tool": call.tool_name, "arguments": call.arguments, "id": call.tool_call_id,
        });
        tokio::select! {
            answer = app.gateway.ask_for("/internal/turn/call", &app.internal_secret, &body, TOOL_TIMEOUT) => answer,
            _ = stop.wait_for(|stop| *stop) => Err("The user has stopped this".into()),
        }
    }
}

#[async_trait::async_trait]
impl ToolHandler for Runner {
    async fn call(&self, call: ToolInvocation) -> Result<ToolResult, SdkError> {
        let found = self.run(&call).await.unwrap_or_else(|error| {
            json!({ "result": { "textResultForLlm": format!("Error: {error}"), "resultType": "failure", "error": error } })
        });
        let (text, success) = answer(&found["result"]);
        let mut results = self.results.lock();
        if results.len() < MAX_TRACED_EVENTS {
            results.insert(call.tool_call_id, found);
        }
        let kind = if success { "success" } else { "failure" };
        Ok(ToolResult::Expanded(ToolResultExpanded::new(text, kind)))
    }
}

/// From what is said of them.
pub fn tools(
    app: &Arc<App>,
    doing: Doing,
    turn: &str,
    listed: &[Value],
    results: &Results,
    stop: &watch::Receiver<bool>,
) -> Vec<Tool> {
    let runner = Arc::new(Runner { doing, app: Arc::downgrade(app), turn: turn.into(), results: results.clone(), stop: stop.clone() });
    let read = |listed: &Value| {
        let name = listed["name"].as_str()?;
        let mut tool = Tool::new(name)
            .with_description(listed["description"].as_str().unwrap_or_default())
            .with_handler(runner.clone());
        if listed["parameters"].is_object() {
            tool = tool.with_parameters(listed["parameters"].clone());
        }
        // The runtime has some of the same name.
        tool.overrides_built_in_tool = true;
        Some(tool)
    };
    listed.iter().filter_map(read).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_ai_reads() {
        assert_eq!(answer(&json!("a")), ("a".into(), true));
        assert_eq!(answer(&json!({ "a": 1 })), (r#"{"a":1}"#.into(), true));
        assert_eq!(answer(&json!({ "textResultForLlm": "no", "resultType": "failure" })), ("no".into(), false));
    }
}
