//! One message to the AI and the events it causes.

use std::{
    collections::VecDeque,
    sync::{Arc, Weak},
    time::Duration,
};

use copilot_sdk::SessionEvent;
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::{
    sync::{Notify, watch},
    time::Instant,
};

use crate::limits::{FIRST_EVENT, MAX_QUEUED_BYTES, MAX_QUEUED_EVENTS, NEXT_EVENT, TOOL_EVENT};

/// Something that happened in a session, as the runtime reported it.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub id: String,
    pub timestamp: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub data: Value,
    /// Set when a sub-agent caused it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
}

impl Event {
    fn local(kind: &str, data: Value) -> Arc<Self> {
        Arc::new(Self {
            id: String::new(),
            timestamp: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            kind: kind.into(),
            data,
            agent_id: None,
        })
    }

    fn error(message: String) -> Arc<Self> {
        Self::local("session.error", json!({ "message": message }))
    }

    pub fn text(&self, key: &str) -> &str {
        self.data.get(key).and_then(Value::as_str).unwrap_or_default()
    }

    /// The last event of a turn.
    pub fn ends_turn(&self) -> bool {
        self.agent_id.is_none() && matches!(&*self.kind, "session.idle" | "session.error")
    }

    fn shows_progress(&self) -> bool {
        matches!(
            &*self.kind,
            "assistant.message_delta"
                | "assistant.streaming_delta"
                | "assistant.message"
                | "assistant.reasoning_delta"
                | "assistant.turn_start"
                | "assistant.turn_end"
                | "tool.execution_start"
                | "tool.execution_complete"
                | "model_call.start"
                | "model_call.end"
        )
    }
}

impl From<SessionEvent> for Event {
    fn from(event: SessionEvent) -> Self {
        Self {
            id: event.id,
            timestamp: event.timestamp,
            kind: event.event_type,
            data: event.data,
            agent_id: event.agent_id,
        }
    }
}

/// Roughly what a value takes in memory.
fn size(value: &Value) -> usize {
    const NODE: usize = size_of::<Value>();
    NODE + match value {
        Value::String(text) => text.len(),
        Value::Array(items) => items.iter().map(size).sum(),
        Value::Object(fields) => fields.iter().map(|(key, value)| NODE + key.len() + size(value)).sum(),
        _ => 0,
    }
}

struct State {
    events: VecDeque<(Arc<Event>, usize)>,
    bytes: usize,
    last: Instant,
    began: bool,
    answering: bool,
    tools: usize,
    closed: bool,
}

/// The events one reader has yet to read.
pub(crate) struct Queue {
    state: Mutex<State>,
    changed: Notify,
}

impl Queue {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                events: VecDeque::new(),
                bytes: 0,
                last: Instant::now(),
                began: false,
                answering: false,
                tools: 0,
                closed: false,
            }),
            changed: Notify::new(),
        })
    }

    /// Returns false if the reader has fallen too far behind.
    fn push(&self, event: &Arc<Event>, size: usize) -> bool {
        let mut state = self.state.lock();
        if state.closed {
            return true;
        }
        state.last = Instant::now();
        state.began |= event.kind == "user.message";
        if !state.began && event.kind == "session.idle" {
            // The end of an earlier turn: one that was stopped, or one that
            // failed, which the runtime reports as an error and then as idle.
            return true;
        }
        state.answering |= event.shows_progress();
        match &*event.kind {
            "tool.execution_start" => state.tools += 1,
            "tool.execution_complete" => state.tools = state.tools.saturating_sub(1),
            _ => {}
        }
        let fits = state.events.len() < MAX_QUEUED_EVENTS && state.bytes + size <= MAX_QUEUED_BYTES;
        if fits {
            state.closed = event.ends_turn();
            state.bytes += size;
            state.events.push_back((event.clone(), size));
        } else {
            let error = Event::error("The answer arrived faster than it could be read.".into());
            state.events.clear();
            state.bytes = 0;
            state.closed = true;
            state.events.push_back((error, 0));
        }
        drop(state);
        self.changed.notify_one();
        fits
    }

    /// Ends the turn with an event of our own, unless it already ended.
    pub(crate) fn finish(&self, event: Arc<Event>) {
        let mut state = self.state.lock();
        if !state.closed {
            state.closed = true;
            state.events.push_back((event, 0));
            drop(state);
            self.changed.notify_one();
        }
    }

    pub(crate) fn is_open(&self) -> bool {
        !self.state.lock().closed
    }

    /// Ends the turn unread. Returns whether it was still going.
    pub(crate) fn close(&self) -> bool {
        let mut state = self.state.lock();
        state.events.clear();
        !std::mem::replace(&mut state.closed, true)
    }

    /// The next event, or `None` after the last. The flag tells that silence
    /// ended the turn, so the runtime may still be working on it.
    pub(crate) async fn next(&self) -> Option<(Arc<Event>, bool)> {
        loop {
            let deadline = {
                let mut state = self.state.lock();
                if let Some((event, size)) = state.events.pop_front() {
                    state.bytes -= size;
                    return Some((event, false));
                }
                if state.closed {
                    return None;
                }
                let silence = state.last.elapsed();
                let allowed = allowed_silence(state.answering, state.tools);
                if silence > allowed {
                    state.closed = true;
                    let error = Event::error(format!(
                        "AI timed out — no response for {}s.",
                        silence.as_secs()
                    ));
                    return Some((error, true));
                }
                state.last + allowed
            };
            let _ = tokio::time::timeout_at(
                deadline + Duration::from_millis(1),
                self.changed.notified(),
            )
            .await;
        }
    }
}

fn allowed_silence(answering: bool, tools: usize) -> Duration {
    match (tools, answering) {
        (0, false) => FIRST_EVENT,
        (0, true) => NEXT_EVENT,
        _ => TOOL_EVENT,
    }
}

/// Hands a session's events to the turns waiting for them. Without a turn they
/// are dropped.
#[derive(Default)]
pub(crate) struct Hub {
    turns: Mutex<Vec<Weak<Queue>>>,
    /// Requests to stop the AI that it has yet to confirm. A message sent
    /// before that would be stopped as well.
    stops: watch::Sender<usize>,
}

/// A request to stop the AI, counted until dropped.
pub(crate) struct Stop(Arc<Hub>);

impl Drop for Stop {
    fn drop(&mut self) {
        self.0.stops.send_modify(|count| *count -= 1);
    }
}

impl Hub {
    pub(crate) fn open(&self) -> Arc<Queue> {
        let queue = Queue::new();
        let mut turns = self.turns.lock();
        turns.retain(is_open);
        turns.push(Arc::downgrade(&queue));
        queue
    }

    pub(crate) fn is_idle(&self) -> bool {
        !self.turns.lock().iter().any(is_open)
    }

    /// Has to be called before the reader can know that its turn is over.
    pub(crate) fn stop(self: &Arc<Self>) -> Stop {
        self.stops.send_modify(|count| *count += 1);
        Stop(self.clone())
    }

    pub(crate) async fn settled(&self) {
        // Fails only without a sender, and that is us.
        let _ = self.stops.subscribe().wait_for(|count| *count == 0).await;
    }

    /// Returns a stop if a reader fell too far behind and was cut off.
    pub(crate) fn publish(self: &Arc<Self>, event: Event) -> Option<Stop> {
        let size = size(&event.data) + size_of::<Event>();
        let event = Arc::new(event);
        let mut kept_up = true;
        let mut turns = self.turns.lock();
        turns.retain(|turn| {
            let Some(queue) = turn.upgrade() else {
                return false;
            };
            kept_up &= queue.push(&event, size);
            queue.is_open()
        });
        (!kept_up).then(|| self.stop())
    }

    pub(crate) fn abort(&self) {
        self.finish(Event::local("session.idle", json!({ "reason": "aborted" })));
    }

    pub(crate) fn fail(&self, message: &str) {
        self.finish(Event::error(message.into()));
    }

    fn finish(&self, event: Arc<Event>) {
        for queue in self.turns.lock().drain(..).filter_map(|turn| turn.upgrade()) {
            queue.finish(event.clone());
        }
    }
}

fn is_open(turn: &Weak<Queue>) -> bool {
    turn.upgrade().is_some_and(|queue| queue.is_open())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(kind: &str, data: Value) -> Event {
        Event::clone(&Event::local(kind, data))
    }

    #[tokio::test(start_paused = true)]
    async fn silence_is_limited_by_what_the_ai_is_doing() {
        for (events, seconds) in [
            (vec![], 120),
            (vec!["user.message"], 120),
            (vec!["assistant.turn_start"], 300),
            (vec!["tool.execution_start"], 600),
            (vec!["tool.execution_start", "tool.execution_complete"], 300),
        ] {
            let hub = Arc::new(Hub::default());
            let queue = hub.open();
            for kind in &events {
                hub.publish(event(kind, json!({})));
                assert_eq!(queue.next().await.unwrap().0.kind, *kind);
            }
            let start = Instant::now();
            let (error, silent) = queue.next().await.unwrap();
            assert_eq!(start.elapsed().as_secs(), seconds, "{events:?}");
            assert_eq!(error.text("message"), format!("AI timed out — no response for {seconds}s."));
            assert!(silent && queue.next().await.is_none());
            assert!(hub.is_idle());
        }
    }

    #[tokio::test]
    async fn a_turn_ends_once() {
        for kind in ["session.idle", "session.error"] {
            let hub = Arc::new(Hub::default());
            let queue = hub.open();
            assert!(!hub.is_idle());
            hub.publish(event("user.message", json!({})));
            queue.next().await.unwrap();
            hub.publish(event("assistant.message", json!({ "content": "hi" })));
            hub.publish(event(kind, json!({})));
            hub.publish(event("assistant.message", json!({})));
            hub.abort();
            assert_eq!(queue.next().await.unwrap().0.text("content"), "hi");
            assert_eq!(queue.next().await.unwrap().0.kind, kind);
            assert!(queue.next().await.is_none());
        }
        let hub = Arc::new(Hub::default());
        let (first, second) = (hub.open(), hub.open());
        hub.abort();
        for queue in [first, second] {
            assert_eq!(queue.next().await.unwrap().0.text("reason"), "aborted");
            assert!(queue.next().await.is_none());
        }
    }

    #[tokio::test]
    async fn the_end_of_an_earlier_turn_does_not_end_the_next() {
        let hub = Arc::new(Hub::default());
        let queue = hub.open();
        hub.publish(event("session.idle", json!({ "mode": "interactive" })));
        hub.publish(event("session.idle", json!({ "aborted": true })));
        assert!(queue.is_open());
        hub.publish(event("user.message", json!({})));
        let mut helper = event("session.idle", json!({}));
        helper.agent_id = Some("helper".into());
        hub.publish(helper);
        assert!(queue.is_open());
        hub.publish(event("session.idle", json!({ "aborted": true })));
        assert!(!queue.is_open());
    }

    #[tokio::test]
    async fn a_reader_that_falls_behind_is_cut_off() {
        for data in [json!({}), json!({ "content": "x".repeat(1024 * 1024) })] {
            let hub = Arc::new(Hub::default());
            let (slow, quick) = (hub.open(), hub.open());
            let mut published = 0;
            while hub.publish(event("assistant.message_delta", data.clone())).is_none() {
                quick.next().await.unwrap();
                published += 1;
                assert!(slow.state.lock().bytes <= MAX_QUEUED_BYTES);
            }
            assert!((30..=MAX_QUEUED_EVENTS).contains(&published));
            assert_eq!(slow.next().await.unwrap().0.kind, "session.error");
            assert!(slow.next().await.is_none());
            assert!(quick.next().await.is_some() && quick.is_open());
        }
    }

    #[test]
    fn events_without_a_turn_are_dropped() {
        let hub = Arc::new(Hub::default());
        drop(hub.open());
        for _ in 0..100_000 {
            assert!(hub.publish(event("assistant.message_delta", json!({}))).is_none());
        }
        assert!(hub.turns.lock().is_empty());
    }
}
