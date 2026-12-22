//! Whether this program works, for whoever watches over it.

use axum::extract::State;
use serde_json::{Value, json};

use std::time::Instant;

use super::previews::{START, memory};
use crate::{
    Shared,
    db::iso,
    http::{Answer, answer},
    limits::HEALTH_TIMEOUT,
};

async fn database(app: &Shared) -> bool {
    tokio::time::timeout(HEALTH_TIMEOUT, app.db.one("SELECT 1 AS one", &[])).await.is_ok_and(|answer| answer.is_ok())
}

pub async fn whole(State(app): State<Shared>) -> Answer {
    let start = Instant::now();
    let database = database(&app).await;
    let took = start.elapsed().as_millis() as u64;
    let node = app.gateway.is_up().await;
    let up = |up| if up { "up" } else { "down" };
    let healthy = database && node;
    let (used, data) = memory().await;
    answer(if healthy { 200 } else { 503 }, json!({
        "status": if healthy { "healthy" } else { "degraded" },
        "timestamp": iso(chrono::Utc::now()),
        "version": env!("CARGO_PKG_VERSION"),
        "uptime": START.elapsed().as_secs_f64(),
        "checks": {
            "database": { "status": up(database), "latencyMs": took },
            "node": { "status": up(node) },
            "memory": { "rssBytes": used, "heapUsedBytes": data, "heapTotalBytes": data },
            "devServers": { "active": app.previews.list().len() },
        },
    }))
}

pub async fn live() -> Answer {
    answer(200, json!({ "status": "alive" }))
}

pub async fn ready(State(app): State<Shared>) -> Answer {
    let why = if !database(&app).await {
        Value::from("database unavailable")
    } else if !app.gateway.is_up().await {
        Value::from("Node unavailable")
    } else {
        return answer(200, json!({ "status": "ready" }));
    };
    answer(503, json!({ "status": "not ready", "reason": why }))
}
