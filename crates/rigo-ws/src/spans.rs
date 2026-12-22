//! Writes trace spans to Postgres, in the tables the API's trace viewer reads.
//!
//! Spans go through a bounded queue. When the database cannot keep up they are
//! dropped, never accumulated.

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use deadpool_postgres::Pool;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::db::{DB_TIMEOUT, Error};
use crate::limits::{MAX_QUEUED_SPANS, SPAN_BATCH, SPAN_FLUSH_INTERVAL};

const SERVICE: &str = "doable-ws";

struct Finished {
    span_id: String,
    trace_id: String,
    parent: Option<String>,
    name: String,
    started: DateTime<Utc>,
    ended: DateTime<Utc>,
    attributes: Map<String, Value>,
    error: Option<String>,
}

impl Finished {
    fn millis(&self) -> i32 {
        (self.ended - self.started)
            .num_milliseconds()
            .clamp(0, i64::from(i32::MAX)) as i32
    }

    fn uuid(&self, key: &str) -> Option<Uuid> {
        self.attributes.get(key)?.as_str()?.parse().ok()
    }
}

/// Starts spans; does nothing when tracing is off.
#[derive(Clone, Default)]
pub struct Tracer {
    tx: Option<mpsc::Sender<Finished>>,
    ratio: f64,
}

/// Recorded when dropped, so no exit path can lose or leak one.
#[derive(Default)]
pub struct Span {
    tx: Option<mpsc::Sender<Finished>>,
    data: Option<Box<Finished>>,
}

fn id(bytes: usize) -> String {
    let mut buffer = [0u8; 16];
    // Failure would only make trace ids collide.
    let _ = getrandom::fill(&mut buffer);
    hex::encode(&buffer[..bytes])
}

impl Tracer {
    /// Reads `TRACING_LEVEL` and `TRACING_SAMPLE_RATIO`.
    pub fn from_env(pool: Option<Pool>) -> Self {
        let level = std::env::var("TRACING_LEVEL").unwrap_or_else(|_| "off".into());
        let ratio = match level.as_str() {
            "off" => return Self::default(),
            "full" | "debug" | "errors-only" => 1.0,
            _ => std::env::var("TRACING_SAMPLE_RATIO")
                .ok()
                .and_then(|v| v.parse().ok())
                .filter(|r: &f64| r.is_finite())
                .unwrap_or(0.05),
        };
        let Some(pool) = pool else {
            return Self::default();
        };
        let (tx, rx) = mpsc::channel(MAX_QUEUED_SPANS);
        tokio::spawn(export(rx, pool));
        Self {
            tx: Some(tx),
            ratio,
        }
    }

    /// Starts a new trace, if this one is sampled.
    pub fn root(&self, name: &str) -> Span {
        let Some(tx) = &self.tx else {
            return Span::default();
        };
        let trace_id = id(16);
        let sample = u32::from_str_radix(&trace_id[..8], 16).unwrap_or(0);
        if f64::from(sample) >= self.ratio * f64::from(u32::MAX) {
            return Span::default();
        }
        Span::start(tx.clone(), trace_id, None, name)
    }
}

impl Span {
    fn start(
        tx: mpsc::Sender<Finished>,
        trace_id: String,
        parent: Option<String>,
        name: &str,
    ) -> Self {
        let now = Utc::now();
        Self {
            tx: Some(tx),
            data: Some(Box::new(Finished {
                span_id: id(8),
                trace_id,
                parent,
                name: name.to_owned(),
                started: now,
                ended: now,
                attributes: Map::new(),
                error: None,
            })),
        }
    }

    pub fn child(&self, name: &str) -> Span {
        match (&self.tx, &self.data) {
            (Some(tx), Some(d)) => Self::start(
                tx.clone(),
                d.trace_id.clone(),
                Some(d.span_id.clone()),
                name,
            ),
            _ => Span::default(),
        }
    }

    pub fn is_recording(&self) -> bool {
        self.data.is_some()
    }

    pub fn set(&mut self, key: &str, value: impl Into<Value>) {
        if let Some(data) = &mut self.data {
            data.attributes.insert(key.to_owned(), value.into());
        }
    }

    pub fn fail(&mut self, message: impl std::fmt::Display) {
        if let Some(data) = &mut self.data {
            data.error = Some(message.to_string());
        }
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        if let (Some(tx), Some(mut data)) = (self.tx.take(), self.data.take()) {
            data.ended = Utc::now();
            let _ = tx.try_send(*data);
        }
    }
}

async fn export(mut rx: mpsc::Receiver<Finished>, pool: Pool) {
    let mut batch = Vec::with_capacity(SPAN_BATCH);
    while rx.recv_many(&mut batch, SPAN_BATCH).await > 0 {
        let spans = Arc::new(std::mem::replace(
            &mut batch,
            Vec::with_capacity(SPAN_BATCH),
        ));
        let full = spans.len() == SPAN_BATCH;
        match tokio::time::timeout(DB_TIMEOUT, write(&pool, &spans)).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::warn!("dropping {} span(s): {e}", spans.len()),
            Err(_) => tracing::warn!("dropping {} span(s): database timed out", spans.len()),
        }
        tokio::time::sleep(if full {
            Duration::ZERO
        } else {
            SPAN_FLUSH_INTERVAL
        })
        .await;
    }
}

async fn write(pool: &Pool, spans: &[Finished]) -> Result<(), Error> {
    let mut client = pool.get().await?;
    let tx = client.transaction().await?;
    let mut traces: Vec<&str> = spans.iter().map(|s| s.trace_id.as_str()).collect();
    traces.sort_unstable();
    traces.dedup();
    let statement = tx
        .prepare_cached(
            "INSERT INTO traces (
               trace_id, started_at, ended_at, duration_ms, workspace_id, user_id, project_id,
               root_span_name, status, error_count, span_count, services
             ) VALUES ($1, $2, $3, $4, NULL, $5, $6, $7, $8, $9, $10, $11)
             ON CONFLICT (trace_id) DO UPDATE SET
               ended_at    = GREATEST(traces.ended_at, EXCLUDED.ended_at),
               duration_ms = GREATEST(traces.duration_ms, EXCLUDED.duration_ms),
               status      = CASE WHEN traces.error_count + EXCLUDED.error_count > 0
                                  THEN 'error' ELSE traces.status END,
               error_count = traces.error_count + EXCLUDED.error_count,
               span_count  = traces.span_count + EXCLUDED.span_count,
               services    = (SELECT array_agg(DISTINCT s)
                              FROM unnest(traces.services || EXCLUDED.services) AS s)",
        )
        .await?;
    for trace in traces {
        let group: Vec<&Finished> = spans.iter().filter(|s| s.trace_id == trace).collect();
        let Some(root) = group.iter().find(|s| s.parent.is_none()).or(group.first()) else {
            continue;
        };
        let errors = group.iter().filter(|s| s.error.is_some()).count() as i32;
        let status = if errors > 0 { "error" } else { "ok" };
        tx.execute(
            &statement,
            &[
                &trace,
                &root.started,
                &root.ended,
                &root.millis(),
                &root.uuid("user_id"),
                &root.uuid("project_id"),
                &root.name,
                &status,
                &errors,
                &(group.len() as i32),
                &[SERVICE].as_slice(),
            ],
        )
        .await?;
    }
    let statement = tx
        .prepare_cached(
            "INSERT INTO spans (
               span_id, trace_id, parent_span_id, name, service, kind, started_at, ended_at,
               duration_ms, status_code, status_message, attributes, events, exception
             ) VALUES ($1, $2, $3, $4, $5, 'internal', $6, $7, $8, $9, $10, $11, '[]'::jsonb, $12)
             ON CONFLICT DO NOTHING",
        )
        .await?;
    for s in spans {
        let code = if s.error.is_some() { "ERROR" } else { "UNSET" };
        let exception = s
            .error
            .as_ref()
            .map(|m| json!({ "type": "Error", "message": m }));
        tx.execute(
            &statement,
            &[
                &s.span_id,
                &s.trace_id,
                &s.parent,
                &s.name,
                &SERVICE,
                &s.started,
                &s.ended,
                &s.millis(),
                &code,
                &s.error,
                &Value::Object(s.attributes.clone()),
                &exception,
            ],
        )
        .await?;
    }
    tx.commit().await?;
    Ok(())
}
