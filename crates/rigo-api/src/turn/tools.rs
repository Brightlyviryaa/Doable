//! The tools that the AI has in a turn. What they answer in full is kept here until the event that says that they are done.

use std::{
    collections::HashMap,
    sync::{Arc, Weak},
};

use parking_lot::Mutex;
use rigo_agent::{SdkError, Tool, ToolInvocation, ToolResult, ToolResultExpanded, tool::ToolHandler};
use serde_json::{Value, json};
use tokio::{sync::watch, time::timeout};

use super::{Running, connected::Connected, doing::Doing, guards::Place, services::Services};
use crate::{App, http::Failure, limits::{MAX_TRACED_EVENTS, TOOL_TIMEOUT}};

/// What a tool answered, by the id of the call: `result` and `resources`.
pub type Results = Arc<Mutex<HashMap<String, Value>>>;

/// Everything that can be done in a turn.
pub struct Runner {
    pub doing: Doing,
    pub services: Services,
    pub connected: Connected,
    pub place: Place,
    /// The runtime has these, which the app has.
    pub app: Weak<App>,
    pub running: Weak<Running>,
    pub results: Results,
    pub stop: watch::Receiver<bool>,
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
    /// What it is told that it can do.
    pub async fn listed(&self, app: &App) -> Result<Vec<Value>, Failure> {
        let mut all = self.doing.listed(app).await?;
        all.extend(self.services.listed.iter().chain(&self.connected.listed).cloned());
        Ok(all)
    }

    async fn go(&self, tool: &str, given: &Value) -> Result<Value, String> {
        if Doing::has(tool) {
            return Ok(json!({ "result": self.doing.run(tool, given).await }));
        }
        let (app, running) = self.app.upgrade().zip(self.running.upgrade()).ok_or("The server is stopping")?;
        if self.services.has(tool) {
            Ok(json!({ "result": self.services.run(&app, &self.place, &running.trace, tool, given).await }))
        } else if self.connected.has(tool) {
            Ok(self.connected.run(&app, &self.place, &running, tool, given).await)
        } else {
            Err(format!("Tool '{tool}' does not exist"))
        }
    }

    async fn run(&self, call: &ToolInvocation) -> Result<Value, String> {
        let mut stop = self.stop.clone();
        tokio::select! {
            found = timeout(TOOL_TIMEOUT, self.go(&call.tool_name, &call.arguments)) => {
                found.unwrap_or_else(|_| Err("It took too long".into()))
            }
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
pub fn tools(runner: Runner, listed: &[Value]) -> Vec<Tool> {
    let runner = Arc::new(runner);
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
