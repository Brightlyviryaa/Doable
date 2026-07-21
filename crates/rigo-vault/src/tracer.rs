//! Timed spans for observability. A tracer without a sink costs nothing.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use serde::Serialize;
use serde_json::{Map, Value};

use crate::types::object;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SpanStatus {
    Ok,
    Error,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Span {
    pub id: String,
    pub name: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    pub attributes: Map<String, Value>,
    /// Epoch milliseconds.
    pub started_at: i64,
    pub ended_at: i64,
    pub duration_ms: i64,
    pub status: SpanStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

type Sink = Arc<dyn Fn(Span) + Send + Sync>;

#[derive(Clone, Default)]
pub struct Tracer {
    sink: Option<Sink>,
}

impl Tracer {
    pub fn new(sink: impl Fn(Span) + Send + Sync + 'static) -> Self {
        Self {
            sink: Some(Arc::new(sink)),
        }
    }

    pub fn start(&self, name: &'static str, attributes: Value) -> SpanHandle {
        self.open(name, None, attributes)
    }

    fn open(&self, name: &'static str, parent_id: Option<String>, attributes: Value) -> SpanHandle {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let open = self.sink.clone().map(|sink| {
            let now = chrono::Utc::now().timestamp_millis();
            let span = Span {
                id: format!("span-{}-{now}", NEXT.fetch_add(1, Ordering::Relaxed)),
                name,
                parent_id,
                attributes: object(attributes),
                started_at: now,
                ended_at: now,
                duration_ms: 0,
                status: SpanStatus::Ok,
                error: None,
            };
            (sink, span)
        });
        SpanHandle { open }
    }
}

/// An open span. Dropping it without `end` or `fail` reports it as cancelled,
/// so an aborted request still shows up in the trace.
pub struct SpanHandle {
    open: Option<(Sink, Span)>,
}

impl SpanHandle {
    pub fn child(&self, name: &'static str, attributes: Value) -> SpanHandle {
        match &self.open {
            Some((sink, span)) => Tracer {
                sink: Some(sink.clone()),
            }
            .open(name, Some(span.id.clone()), attributes),
            None => SpanHandle { open: None },
        }
    }

    pub fn end(mut self, extra: Value) {
        self.finish(None, extra);
    }

    pub fn fail(mut self, error: impl ToString) {
        self.finish(Some(error.to_string()), Value::Null);
    }

    fn finish(&mut self, error: Option<String>, extra: Value) {
        if let Some((sink, mut span)) = self.open.take() {
            span.ended_at = chrono::Utc::now().timestamp_millis();
            span.duration_ms = span.ended_at - span.started_at;
            span.status = if error.is_some() {
                SpanStatus::Error
            } else {
                SpanStatus::Ok
            };
            span.error = error;
            span.attributes.extend(object(extra));
            sink(span);
        }
    }
}

impl Drop for SpanHandle {
    fn drop(&mut self) {
        self.finish(Some("cancelled".into()), Value::Null);
    }
}
