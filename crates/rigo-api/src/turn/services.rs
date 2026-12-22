//! Services that are connected, as tools for the AI. Their code runs in Node.

use std::collections::HashMap;

use futures_util::{FutureExt, StreamExt, stream};
use serde_json::{Map, Value, json};

use super::{guards::Place, trace::Trace};
use crate::{
    App, Shared,
    http::Failure,
    integrations::find,
    limits::{MAX_OPENING, MAX_TURN_TOOLS, TOOL_TIMEOUT},
    mcp::plain,
    params,
};

#[derive(Default)]
pub struct Services {
    /// The service and the action of each.
    known: HashMap<String, (String, String)>,
    pub listed: Vec<Value>,
}

fn name(service: &str, action: &str) -> String {
    let (service, action) = (plain(service), plain(action));
    let action = action.strip_prefix(&format!("{service}_")).unwrap_or(&action);
    format!("{service}_{action}")
}

/// What an action has to be given, as JSON Schema.
fn schema(properties: &Value) -> Value {
    let mut known = Map::new();
    let mut required = Vec::new();
    for (name, about) in properties.as_object().into_iter().flatten() {
        let kind = about["type"].as_str().unwrap_or_default();
        if name == "auth" || kind == "MARKDOWN" || about.is_null() {
            continue;
        }
        let mut one = match kind {
            "NUMBER" => json!({ "type": "number" }),
            "CHECKBOX" => json!({ "type": "boolean" }),
            "JSON" | "OBJECT" => json!({ "type": "object" }),
            "DYNAMIC" => json!({ "type": "object", "additionalProperties": true }),
            // What they have in them is not known, and models want to be told.
            "ARRAY" => json!({ "type": "array", "items": {} }),
            "MULTI_SELECT_DROPDOWN" | "STATIC_MULTI_SELECT_DROPDOWN" => json!({ "type": "array", "items": { "type": "string" } }),
            "FILE" => json!({ "type": "string", "description": "File content as a URL or base64-encoded data" }),
            _ => json!({ "type": "string" }),
        };
        // They are in one more `options` when the service says so itself.
        let options = about["options"].as_array().or(about["options"]["options"].as_array());
        if let Some(options) = options.filter(|options| kind == "STATIC_DROPDOWN" && !options.is_empty()) {
            let text = |value: &Value| value.as_str().map_or_else(|| value.to_string(), str::to_owned);
            one["enum"] = options.iter().map(|option| text(option.get("value").unwrap_or(option))).collect();
        }
        if let Some(text) = about["description"].as_str().filter(|text| !text.is_empty()).or(about["displayName"].as_str()) {
            one["description"] = text.into();
        }
        known.insert(name.clone(), one);
        if about["required"] == true {
            required.push(name.as_str());
        }
    }
    json!({ "type": "object", "properties": known, "required": required })
}

impl Services {
    pub async fn open(app: &Shared, place: &Place) -> Result<Self, Failure> {
        const CONNECTED: &str = "
            SELECT DISTINCT integration_id AS id FROM integration_connections
            WHERE workspace_id = $1 AND status = 'active'
              AND (scope = 'workspace' OR scope = 'project' AND project_id = $2 OR scope = 'user' AND user_id = $3)
            ORDER BY 1";
        let rows = app.db.all(CONNECTED, params![&place.workspace, place.project, place.user]).await?;
        let ids = rows.iter().filter_map(|row| row["id"].as_str()).filter(|id| find(id).is_some()).map(str::to_owned);
        let asked = ids.map(|id| {
            let app = app.clone();
            async move {
                let asked = json!({ "integration": id, "full": true });
                let actions = app.gateway.ask("/internal/actions", &app.internal_secret, &asked).await;
                (id, actions)
            }
            .boxed()
        });
        let asked: Vec<_> = asked.collect();
        let answers: Vec<_> = stream::iter(asked).buffered(MAX_OPENING).collect().await;
        let mut found = Self::default();
        for (id, actions) in answers {
            match actions {
                Ok(actions) => found.add(&id, &actions),
                Err(error) => tracing::warn!("the AI cannot use {id}: {error}"),
            }
        }
        Ok(found)
    }

    fn add(&mut self, service: &str, actions: &Value) {
        let shown = find(service).and_then(|one| one["displayName"].as_str()).unwrap_or(service);
        for about in actions.as_array().into_iter().flatten() {
            let Some(action) = about["name"].as_str() else { continue };
            let tool = name(service, action);
            if self.known.len() >= MAX_TURN_TOOLS || self.known.contains_key(&tool) {
                continue;
            }
            let text = about["description"].as_str().filter(|text| !text.is_empty()).map(str::to_owned);
            let text = text.unwrap_or_else(|| format!("{shown}: {}", about["displayName"].as_str().unwrap_or(action)));
            self.listed.push(json!({ "name": tool, "description": text, "parameters": schema(&about["props"]) }));
            self.known.insert(tool, (service.to_owned(), action.to_owned()));
        }
    }

    pub fn has(&self, tool: &str) -> bool {
        self.known.contains_key(tool)
    }

    pub async fn run(&self, app: &App, place: &Place, trace: &Trace, tool: &str, given: &Value) -> Value {
        let Some((service, action)) = self.known.get(tool) else { return Value::Null };
        let asked = json!({
            "integrationId": service, "actionName": action, "props": given, "userId": place.user.to_string(),
            "workspaceId": place.workspace, "projectId": place.project.to_string(),
        });
        let mut result = match app.gateway.ask_for("/internal/action", &app.internal_secret, &asked, TOOL_TIMEOUT).await {
            Ok(result) => result,
            Err(error) => return json!({ "success": false, "output": "", "error": error }),
        };
        for call in result["httpTraces"].as_array().into_iter().flatten().take(20) {
            trace.note("integration_http", call);
        }
        if result["success"] == true {
            let output = match result["output"].take() {
                Value::Null => String::new(),
                Value::String(text) => text,
                other => format!("{other:#}"),
            };
            return json!({ "success": true, "output": output });
        }
        let why = result["error"].as_str().unwrap_or("Action failed");
        let mut answer = json!({ "success": false, "output": "", "error": why });
        let lower = why.to_lowercase();
        if ["not connected to", "credentials_missing", "credential_missing"].iter().any(|sign| lower.contains(sign)) {
            answer["_sseHint"] = "integration_required".into();
            answer["integrationId"] = service.as_str().into();
            answer["reason"] = format!("to call {action}").into();
        }
        answer
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_are_tools() {
        let mut services = Services::default();
        services.add("google-sheets", &json!([
            { "name": "google-sheets-insert_row", "description": "", "displayName": "Insert", "props": {
                "auth": { "type": "OAUTH2" }, "note": { "type": "MARKDOWN" },
                "values": { "type": "ARRAY", "displayName": "Values", "required": true },
                "mode": { "type": "STATIC_DROPDOWN", "options": { "options": [{ "label": "One", "value": 1 }] } },
            } },
            { "name": "google_sheets_insert-row" },
        ]));
        assert_eq!(services.listed.len(), 1, "the other has the same name");
        let tool = &services.listed[0];
        assert_eq!(tool["name"], "google_sheets_insert_row");
        assert!(tool["description"].as_str().unwrap().ends_with(": Insert"));
        assert_eq!(tool["parameters"], json!({ "type": "object", "required": ["values"], "properties": {
            "values": { "type": "array", "items": {}, "description": "Values" }, "mode": { "type": "string", "enum": ["1"] },
        } }));
    }
}
