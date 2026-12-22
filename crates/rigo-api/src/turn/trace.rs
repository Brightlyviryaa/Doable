//! Writes down what happens in a turn, for whoever looks into it later.

use std::{collections::HashMap, time::Instant};

use chrono::{DateTime, SecondsFormat, Utc};
use parking_lot::Mutex;
use rigo_common::db::Error;
use serde_json::{Value, json};

use super::usage::{Payer, Usage};
use crate::{db::{Db, json as param}, limits::{MAX_TRACED, MAX_TRACED_EVENTS}, params, redact};

/// Of an argument or a result.
const MAX_TEXT: usize = 32_000;
/// Texts that come in pieces are written down together up to this.
const MAX_JOINED: usize = 4000;

pub struct Trace {
    start: Instant,
    began: DateTime<Utc>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    events: Vec<Value>,
    size: usize,
    /// Those for which there was no room.
    left_out: u64,
    saved: Option<(String, usize)>,
    tools: HashMap<String, (String, Instant)>,
    calls: i64,
    rounds: i64,
    thought: usize,
    said: usize,
    heard: u64,
    first: Option<i64>,
    session: Option<String>,
    message: Option<String>,
    model: Option<String>,
    errors: Vec<String>,
}

/// What kind of error it is.
fn category(message: &str) -> &'static str {
    const KINDS: [(&str, &[&str]); 11] = [
        ("AUTH", &["auth", "forbidden", "401", "403"]),
        ("TIMEOUT", &["timeout", "timed out", "deadline"]),
        ("RATE_LIMIT", &["rate limit", "429", "too many"]),
        ("NETWORK", &["network", "econnrefused", "econnreset", "enotfound", "dns", "socket"]),
        ("NOT_FOUND", &["not found", "404"]),
        ("PARSE", &["parse", "json", "syntax", "unexpected token"]),
        ("PERMISSION", &["permission", "denied", "access"]),
        ("QUOTA", &["quota", "limit", "exceeded"]),
        ("SERVER", &["500", "502", "503", "504", "internal server error", "bad gateway", "service unavailable"]),
        ("SESSION", &["session", "not started", "stopped", "disconnected"]),
        ("UNKNOWN", &[""]),
    ];
    let message = message.to_lowercase();
    KINDS.iter().find(|(_, signs)| signs.iter().any(|sign| message.contains(sign))).map_or("UNKNOWN", |(kind, _)| kind)
}

/// Shortens all long texts in it, and removes secrets.
fn short(value: &Value) -> Value {
    match value {
        Value::String(text) if text.len() > MAX_TEXT => {
            let end = text.floor_char_boundary(MAX_TEXT);
            format!("{}... [{} chars truncated]", redact::text(&text[..end]), text.len() - end).into()
        }
        Value::String(text) => redact::text(text).into(),
        Value::Array(items) => items.iter().take(500).map(short).collect(),
        Value::Object(fields) => fields.iter().map(|(name, value)| (name.clone(), short(value))).collect(),
        other => other.clone(),
    }
}

impl Default for Trace {
    fn default() -> Self {
        Self { start: Instant::now(), began: Utc::now(), state: Mutex::default() }
    }
}

impl Trace {
    pub fn elapsed(&self) -> i64 {
        self.start.elapsed().as_millis() as i64
    }

    pub fn began(&self) -> DateTime<Utc> {
        self.began
    }

    pub fn push(&self, kind: &str, data: Value) {
        self.add(&mut self.state.lock(), kind, data);
    }

    fn add(&self, state: &mut State, kind: &str, data: Value) {
        let ts = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
        let event = json!({ "ts": ts, "elapsed_ms": self.elapsed(), "type": kind, "data": data });
        let size = event.to_string().len();
        if state.events.len() >= MAX_TRACED_EVENTS || state.size + size > MAX_TRACED {
            state.left_out += 1;
            return;
        }
        state.size += size;
        state.events.push(event);
    }

    /// Something that a tool or a service says, which may have secrets.
    pub fn note(&self, kind: &str, data: &Value) {
        self.push(kind, short(data));
    }

    fn join(&self, kind: &str, text: &str, total: impl Fn(&mut State) -> &mut usize) {
        let mut guard = self.state.lock();
        let state = &mut *guard;
        state.first.get_or_insert_with(|| self.elapsed());
        let total = total(state);
        *total += text.chars().count();
        if let Some(last) = state.events.last_mut().filter(|last| last["type"] == kind)
            && let Value::String(joined) = &mut last["data"]["text"]
            && joined.len() < MAX_JOINED
            && state.size < MAX_TRACED
        {
            joined.push_str(text);
            state.size += text.len();
            return;
        }
        self.add(state, kind, json!({ "text": text }));
    }

    pub fn said(&self, text: &str) {
        self.join("text_delta", text, |state| &mut state.said);
    }

    pub fn thought(&self, text: &str) {
        self.join("thinking_delta", text, |state| &mut state.thought);
    }

    /// An event of the runtime, except for the pieces of texts.
    pub fn heard(&self, kind: &str, data: &Value) {
        let mut state = self.state.lock();
        state.heard += 1;
        if kind.ends_with("_delta") {
            return;
        }
        let event = json!({ "seq": state.heard, "sdk_type": kind, "data": short(data) });
        self.add(&mut state, "sdk_event", event);
    }

    pub fn tool(&self, call: &str, name: &str, arguments: &Value) {
        let mut state = self.state.lock();
        state.calls += 1;
        if state.tools.len() < MAX_TRACED_EVENTS {
            state.tools.insert(call.to_owned(), (name.to_owned(), Instant::now()));
        }
        self.add(&mut state, "tool_start", json!({ "name": name, "tool_key": call, "args": short(arguments) }));
    }

    pub fn tool_ended(&self, call: &str, name: &str, success: bool, result: &Value) {
        let mut state = self.state.lock();
        let took = state.tools.remove(call).map(|(_, since)| since.elapsed().as_millis() as u64);
        let event = json!({
            "name": name, "tool_key": call, "duration_ms": took, "result": short(result), "success": success,
        });
        self.add(&mut state, "tool_end", event);
    }

    pub fn again(&self, count: i64, reason: &str) {
        let mut state = self.state.lock();
        state.rounds = count;
        self.add(&mut state, "auto_continue", json!({ "count": count, "reason": reason }));
    }

    pub fn error(&self, message: &str, context: &str) {
        let (category, message) = (category(message), redact::text(message));
        let mut state = self.state.lock();
        if state.errors.len() < 20 {
            state.errors.push(format!("[{category}] {message}"));
        }
        self.add(&mut state, "error", json!({ "message": message, "context": context, "category": category }));
    }

    pub fn session(&self, id: &str) {
        self.state.lock().session = Some(id.to_owned());
    }

    pub fn message(&self, id: &str) {
        self.state.lock().message = Some(id.to_owned());
    }

    pub fn model(&self, model: Option<&str>) {
        self.state.lock().model = model.map(str::to_owned);
    }

    /// For the page that shows it while it happens.
    pub fn shown(&self) -> Value {
        let state = self.state.lock();
        json!({ "active": true, "events": state.events, "summary": {
            "durationMs": self.elapsed(), "ttftMs": state.first, "toolCallCount": state.calls,
            "autoContinueCount": state.rounds, "thinkingChars": state.thought, "responseChars": state.said,
            "sdkEventCount": state.heard, "eventCount": state.events.len(),
        }})
    }

    /// Saves it, so that something is there if this program stops.
    pub async fn save(&self, db: &Db, payer: &Payer) -> Result<(), Error> {
        const ADD: &str = "
            INSERT INTO chat_traces (project_id, session_id, message_id, user_id, workspace_id, turn_started_at,
              tool_call_count, auto_continue_count, thinking_chars, response_chars, model, events, status, provider,
              provider_label, duration_ms)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, 'streaming', $13, $14, $15) RETURNING id";
        const CHANGE: &str = "
            UPDATE chat_traces SET session_id = $2, message_id = $3, tool_call_count = $4, auto_continue_count = $5,
              thinking_chars = $6, response_chars = $7, model = $8, events = $9, duration_ms = $10
            WHERE id = $1";
        let (query, values, count) = {
            let state = self.state.lock();
            let count = state.events.len();
            let events = param(&json!(state.events));
            let (session, message, model) = (state.session.as_deref(), state.message.as_deref(), state.model.as_deref());
            let numbers = [state.calls, state.rounds, state.thought as i64, state.said as i64];
            match &state.saved {
                Some((_, saved)) if *saved == count => return Ok(()),
                Some((id, _)) => (CHANGE, params![
                    id, session, message, numbers[0], numbers[1], numbers[2], numbers[3], model, events, self.elapsed(),
                ].to_vec(), count),
                None => (ADD, params![
                    payer.project, session, message, payer.user, &payer.workspace, self.began.to_rfc3339(), numbers[0],
                    numbers[1], numbers[2], numbers[3], model, events, payer.how, &payer.label, self.elapsed(),
                ].to_vec(), count),
            }
        };
        let row = db.one(query, &values).await?;
        let mut state = self.state.lock();
        if let Some(id) = row.and_then(|row| row["id"].as_str().map(str::to_owned)) {
            state.saved = Some((id, count));
        } else if let Some(saved) = &mut state.saved {
            saved.1 = count;
        }
        Ok(())
    }

    /// Saves the whole of it: `completed`, `error` or `aborted`.
    pub async fn finish(&self, db: &Db, payer: &Payer, usage: &Usage, status: &str) -> Result<(), Error> {
        {
            let mut state = self.state.lock();
            let done = json!({
                "status": status, "duration_ms": self.elapsed(), "ttft_ms": state.first,
                "tool_call_count": state.calls, "auto_continue_count": state.rounds, "thinking_chars": state.thought,
                "response_chars": state.said, "sdk_event_count": state.heard, "total_trace_events": state.events.len(),
                "left_out": state.left_out,
            });
            // There is always room for this one.
            state.size = 0;
            state.events.truncate(MAX_TRACED_EVENTS - 1);
            self.add(&mut state, "done", done);
            if let Some(saved) = &mut state.saved {
                saved.1 = usize::MAX;
            }
        }
        self.save(db, payer).await?;
        const QUERY: &str = "
            UPDATE chat_traces SET turn_ended_at = now(), ttft_ms = $2, prompt_tokens = $3, completion_tokens = $4,
              thinking_tokens = $5, total_tokens = $6, estimated_cost_usd = $7, model = coalesce(nullif($8, ''), model),
              status = $9, error_message = $10
            WHERE id = $1";
        let values = {
            let state = self.state.lock();
            let Some((id, _)) = &state.saved else { return Ok(()) };
            let errors = (status == "error" && !state.errors.is_empty()).then(|| state.errors.join("; "));
            params![
                id, state.first, usage.read, usage.written, usage.thought, usage.read + usage.written, usage.cost,
                &usage.model, status, errors,
            ].to_vec()
        };
        db.all(QUERY, &values).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trace_does_not_grow_without_end() {
        let trace = Trace::default();
        trace.said("a");
        trace.said("b");
        assert_eq!(trace.shown()["events"].as_array().unwrap().len(), 1);
        for _ in 0..20_000 {
            trace.thought(&"x".repeat(100));
            trace.push("status", json!("y".repeat(300)));
        }
        let state = trace.state.lock();
        assert!(state.events.len() <= MAX_TRACED_EVENTS && state.size <= MAX_TRACED + MAX_JOINED);
        assert!(state.left_out > 0);
        assert_eq!(state.thought, 2_000_000);
    }

    #[test]
    fn long_texts_are_cut() {
        let cut = short(&json!({ "a": ["é".repeat(MAX_TEXT)] }));
        assert!(cut["a"][0].as_str().unwrap().ends_with("... [32000 chars truncated]"));
        assert_eq!(category("Request failed with 429"), "RATE_LIMIT");
        assert_eq!(category("what?"), "UNKNOWN");
    }
}
