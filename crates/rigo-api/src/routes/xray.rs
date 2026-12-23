//! What connected services are doing, for admins of the platform.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use serde_json::Value;

use super::whole_number;
use crate::{
    Shared,
    http::{Answer, PlatformAdmin, data, fail},
};

type Asked = Query<HashMap<String, String>>;

fn number(asked: &HashMap<String, String>, name: &str, usual: i64) -> i64 {
    asked.get(name).and_then(|text| whole_number(text)).filter(|number| *number > 0).unwrap_or(usual)
}

pub async fn active(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    data(app.actions.watch.active(0))
}

pub async fn stuck(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, Query(asked): Asked) -> Answer {
    data(app.actions.watch.active(number(&asked, "threshold", 30_000)))
}

pub async fn all_stats(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    data(app.actions.watch.all_stats())
}

pub async fn stats(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, Path(id): Path<String>) -> Answer {
    data(app.actions.watch.stats(&id))
}

pub async fn history(
    State(app): State<Shared>,
    PlatformAdmin(_): PlatformAdmin,
    Path(id): Path<String>,
    Query(asked): Asked,
) -> Answer {
    data(app.actions.watch.history(&id, usize::try_from(number(&asked, "limit", 20).min(100)).unwrap_or(20)))
}

pub async fn call(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, Path(id): Path<String>) -> Answer {
    match app.actions.watch.call(&id) {
        Value::Null => fail(404, "Call not found"),
        call => data(call),
    }
}
