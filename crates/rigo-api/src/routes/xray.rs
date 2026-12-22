//! What the services that Node calls are doing, for admins of the platform. Node
//! remembers it, and forgets it when it ends.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use serde_json::{Value, json};

use super::whole_number;
use crate::{
    Shared,
    http::{Answer, PlatformAdmin, data, fail},
};

type Asked = Query<HashMap<String, String>>;

async fn node(app: &Shared, what: &str, mut more: Value) -> Result<Value, String> {
    more["what"] = what.into();
    Ok(app.gateway.ask("/internal/xray", &app.internal_secret, &more).await?["found"].take())
}

fn number(asked: &HashMap<String, String>, name: &str, usual: i64) -> i64 {
    asked.get(name).and_then(|text| whole_number(text)).filter(|number| *number > 0).unwrap_or(usual)
}

pub async fn active(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    data(node(&app, "active", json!({})).await?)
}

pub async fn stuck(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, Query(asked): Asked) -> Answer {
    data(node(&app, "stuck", json!({ "limit": number(&asked, "threshold", 30_000) })).await?)
}

pub async fn all_stats(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    data(node(&app, "all-stats", json!({})).await?)
}

pub async fn stats(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, Path(id): Path<String>) -> Answer {
    data(node(&app, "stats", json!({ "id": id })).await?)
}

pub async fn history(
    State(app): State<Shared>,
    PlatformAdmin(_): PlatformAdmin,
    Path(id): Path<String>,
    Query(asked): Asked,
) -> Answer {
    data(node(&app, "history", json!({ "id": id, "limit": number(&asked, "limit", 20).min(100) })).await?)
}

pub async fn call(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, Path(id): Path<String>) -> Answer {
    match node(&app, "call", json!({ "id": id })).await? {
        Value::Null => fail(404, "Call not found"),
        call => data(call),
    }
}

pub async fn spans(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, Query(asked): Asked) -> Answer {
    let text = |name: &str| asked.get(name).filter(|text| !text.is_empty());
    let more = json!({ "source": text("source"), "name": text("name"), "limit": number(&asked, "limit", 50).min(200) });
    data(node(&app, "spans", more).await?)
}

pub async fn span_stats(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    data(node(&app, "span-stats", json!({})).await?)
}
