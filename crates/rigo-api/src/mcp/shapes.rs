//! What tools answer, in short. The AI writes programs that use them, and has to
//! know the names in the answers. So those that only read are tried out.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};
use tokio::time::{Instant, timeout, timeout_at};

use super::Server;
use crate::limits::{MAX_SAMPLED, MAX_SHAPE, SAMPLE_TIMEOUT, SAMPLES_TIMEOUT};

/// How much of an answer is looked at.
const MAX_DEPTH: usize = 3;
const MAX_KEYS: usize = 24;
const MAX_RECORDS: usize = 16;
const MAX_VALUES: usize = 6;
const MAX_TEXT: usize = 40;

/// Real values by the names of their fields, for tools that want one.
type Seen = Map<String, Value>;
const MAX_NAMES: usize = 500;
const MAX_SEEN: usize = 8;

/// Whether a tool changes nothing, as it says or by its name.
fn only_reads(tool: &Value) -> bool {
    macro_rules! words {
        ($words:literal) => {
            LazyLock::new(|| Regex::new(concat!("(?i)(^|[_-])(", $words, ")([_-]|$)")).expect("a constant"))
        };
    }
    static READS: LazyLock<Regex> = words!(
        "list|get|query|search|fetch|read|find|show|describe|count|summary|summarize|view|lookup|retrieve|explore|browse|\
         stat|status|detail|details|info|all"
    );
    static WRITES: LazyLock<Regex> = words!(
        "create|update|delete|remove|write|set|add|insert|put|post|send|patch|drop|modify|edit|upload|cancel|approve|\
         reject|execute|run|trigger|apply|release|assign|revoke|disable|enable|move|copy|rename|restore|purge|archive|\
         import|export|sync|register|provision|deploy|start|stop|restart|kill|destroy|reset|generate|submit|publish|share|\
         grant|invite|login|logout|authorize"
    );
    let name = tool["name"].as_str().unwrap_or_default();
    tool["annotations"]["readOnlyHint"].as_bool().unwrap_or_else(|| READS.is_match(name) && !WRITES.is_match(name))
}

/// What a tool has to be given, if that is known.
fn arguments(tool: &Value, seen: &Seen) -> Option<Value> {
    let schema = &tool["inputSchema"];
    let wanted = schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str);
    let value = |name: &str| {
        let about = &schema["properties"][name];
        if let Some(first) = about["enum"].get(0) {
            return Some(first.clone());
        } else if !about["default"].is_null() {
            return Some(about["default"].clone());
        }
        match about["type"].as_str() {
            Some("boolean") => Some(false.into()),
            Some("array") => Some(json!([])),
            Some("object") => Some(json!({})),
            kind => alike(name, kind, seen),
        }
    };
    wanted.map(|name| Some((name.to_owned(), value(name)?))).collect::<Option<Map<_, _>>>().map(Value::Object)
}

/// A value of a field with this name, or with one that has it inside.
fn alike(name: &str, kind: Option<&str>, seen: &Seen) -> Option<Value> {
    let short = |name: &str| -> String {
        name.chars().filter(char::is_ascii_alphanumeric).map(|one| one.to_ascii_lowercase()).collect()
    };
    let fits = |value: &&Value| match kind {
        Some("number" | "integer") => value.is_number(),
        None | Some("string") => value.is_string() || value.is_number(),
        _ => true,
    };
    let name = short(name);
    let mut other = None;
    for (field, values) in seen {
        let field = short(field);
        if name.is_empty() || field.is_empty() || !(field.contains(&name) || name.contains(&field)) {
            continue;
        }
        let Some(found) = values.as_array().and_then(|values| values.iter().find(fits)) else { continue };
        if field == name {
            return Some(found.clone());
        }
        other.get_or_insert(found);
    }
    other.cloned()
}

fn remember(value: &Value, seen: &mut Seen, depth: usize) {
    if depth > MAX_DEPTH * 2 {
        return;
    }
    match value {
        Value::Array(values) => values.iter().take(MAX_RECORDS).for_each(|value| remember(value, seen, depth + 1)),
        Value::Object(fields) => {
            for (name, value) in fields.iter().filter(|(name, _)| *name != "_meta") {
                match value {
                    Value::Array(_) | Value::Object(_) => remember(value, seen, depth + 1),
                    Value::Null => {}
                    Value::String(text) if text.is_empty() || text.len() > 1000 => {}
                    _ if seen.len() >= MAX_NAMES && !seen.contains_key(name) => {}
                    _ => {
                        let values = seen.entry(name.as_str()).or_insert_with(|| json!([]));
                        if let Some(values) = values.as_array_mut().filter(|all| all.len() < MAX_SEEN && !all.contains(value)) {
                            values.push(value.clone());
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

fn shown(value: &Value) -> String {
    match value {
        Value::String(text) => {
            let more = if text.chars().nth(MAX_TEXT).is_some() { "…" } else { "" };
            json!(format!("{}{more}", text.chars().take(MAX_TEXT).collect::<String>())).to_string()
        }
        value => value.to_string(),
    }
}

/// All values that a field has in some records.
fn describe(values: &[&Value], depth: usize) -> String {
    if values.is_empty() {
        return "any".into();
    }
    if let Some(lists) = values.iter().map(|value| value.as_array()).collect::<Option<Vec<_>>>() {
        let most = lists.iter().map(|list| list.len()).max().unwrap_or(0);
        let items: Vec<_> = lists.into_iter().flatten().take(MAX_RECORDS).collect();
        return format!("array[{most}] of {}", describe(&items, depth + 1));
    }
    if let Some(records) = values.iter().map(|value| value.as_object()).collect::<Option<Vec<_>>>() {
        let mut names: Vec<&str> = Vec::new();
        for name in records.iter().flat_map(|record| record.keys()).filter(|name| *name != "_meta") {
            // One more, to know that there are more.
            if names.len() <= 1000 && !names.contains(&name.as_str()) {
                names.push(name);
            }
        }
        if depth >= MAX_DEPTH || names.is_empty() {
            return "object".into();
        }
        let mut parts: Vec<_> = names.iter().take(MAX_KEYS).map(|name| {
            let values: Vec<_> = records.iter().filter_map(|record| record.get(*name)).collect();
            format!("{name}: {}", describe(&values, depth + 1))
        }).collect();
        if names.len() > MAX_KEYS {
            parts.push(format!("…+{} more", names.len() - MAX_KEYS));
        }
        return format!("{{ {} }}", parts.join(", "));
    }
    let single: Vec<_> = values.iter().filter(|value| !value.is_array() && !value.is_object()).collect();
    let mut different: Vec<&Value> = Vec::new();
    for value in single.iter().filter(|value| !value.is_null()) {
        if different.len() <= MAX_VALUES && !different.contains(value) {
            different.push(value);
        }
    }
    let kind = match different.first() {
        Some(Value::String(_)) => "string",
        Some(Value::Number(_)) => "number",
        Some(_) => "boolean",
        None if single.is_empty() => return "any".into(),
        None => return "null".into(),
    };
    match different.len() {
        2..=MAX_VALUES => {
            let values: Vec<_> = different.into_iter().map(shown).collect();
            format!("{kind} (values: {})", values.join(" | "))
        }
        _ => format!("{kind} (e.g. {})", shown(different[0])),
    }
}

/// What an answer looks like, and itself, if it is JSON.
fn read(answer: &Value) -> Option<(String, Value)> {
    if answer["isError"] == true {
        return None;
    }
    let texts = answer["content"].as_array()?.iter().filter(|part| part["type"] == "text");
    let text = texts.filter_map(|part| part["text"].as_str()).collect::<Vec<_>>().join("\n");
    let value: Value = serde_json::from_str(&text).ok()?;
    let mut shape = format!("result.data = {}", describe(&[&value], 0));
    if shape.chars().nth(MAX_SHAPE).is_some() {
        shape = shape.chars().take(MAX_SHAPE).chain(" …}".chars()).collect();
    }
    Some((shape, value))
}

/// Tries the tools of a server out: first those that want nothing special, then
/// others with values that the first ones gave.
pub async fn find(server: &mut Server, tools: &[Value]) -> Map<String, Value> {
    let (mut shapes, mut seen, none) = (Map::new(), Seen::new(), Seen::new());
    let tried: Vec<_> = tools.iter().filter(|tool| only_reads(tool)).take(MAX_SAMPLED).collect();
    for again in [false, true] {
        let end = Instant::now() + SAMPLES_TIMEOUT;
        for tool in &tried {
            let name = tool["name"].as_str().unwrap_or_default();
            if shapes.contains_key(name) {
                continue;
            }
            // What the first round has tried need not be tried again.
            if again && arguments(tool, &none).is_some() {
                continue;
            }
            let Some(given) = arguments(tool, if again { &seen } else { &none }) else { continue };
            let Ok(answer) = timeout_at(end, timeout(SAMPLE_TIMEOUT, server.call(name, &given))).await else { break };
            let Some((shape, value)) = answer.ok().and_then(Result::ok).as_ref().and_then(read) else { continue };
            shapes.insert(name.to_owned(), shape.into());
            remember(&value, &mut seen, 0);
        }
    }
    shapes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_described() {
        let value = json!({ "rows": [
            { "id": 1, "state": "open", "tags": [], "at": null, "_meta": 1 },
            { "id": 2, "state": "closed", "by": { "name": "x".repeat(50) } },
        ], "more": false });
        let answer = json!({ "content": [{ "type": "text", "text": value.to_string() }] });
        let (shape, value) = read(&answer).unwrap();
        assert_eq!(shape, format!(
            "result.data = {{ rows: array[2] of {{ id: number (values: 1 | 2), state: string (values: \"open\" | \"closed\"), \
             tags: array[0] of any, at: null, by: object }}, more: boolean (e.g. false) }}"
        ));
        let mut seen = Seen::new();
        remember(&value, &mut seen, 0);
        let tool = |properties: Value, required: Value| json!({ "inputSchema": { "properties": properties, "required": required } });
        let find = tool(json!({ "row_id": { "type": "integer" }, "all": { "type": "boolean" } }), json!(["row_id", "all"]));
        assert_eq!(arguments(&find, &Seen::new()), None);
        assert_eq!(arguments(&find, &seen), Some(json!({ "row_id": 1, "all": false })));
        assert_eq!(arguments(&tool(json!({ "x": { "enum": ["a"] } }), json!(["x"])), &Seen::new()), Some(json!({ "x": "a" })));
        assert_eq!(arguments(&json!({}), &seen), Some(json!({})));
        assert!(read(&json!({ "content": [{ "type": "text", "text": "words" }] })).is_none());
    }

    #[test]
    fn only_what_reads_is_tried() {
        let named = |name: &str| only_reads(&json!({ "name": name }));
        assert!(named("list-users") && named("get_all") && !named("send") && !named("get_or_create_x") && !named("target"));
        assert!(only_reads(&json!({ "name": "send", "annotations": { "readOnlyHint": true } })));
        assert!(!only_reads(&json!({ "name": "get", "annotations": { "readOnlyHint": false } })));
    }
}
