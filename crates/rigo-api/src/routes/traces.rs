//! What happened during turns of the AI, for those who may see the project, and
//! during any request, for admins of the platform.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use serde_json::json;
use uuid::Uuid;

use super::{open_project, whole_number};
use crate::{
    Shared,
    audit::Client,
    db::is_misread,
    http::{Answer, PlatformAdmin, User, answer, data, fail},
    params,
};

type Asked = Query<HashMap<String, String>>;

const MISSING: &str = "Trace not found";

macro_rules! turn {
    () => {
        "id, project_id, session_id, message_id, user_id, turn_started_at, turn_ended_at, duration_ms, ttft_ms,
         tool_call_count, auto_continue_count, thinking_chars, response_chars, prompt_tokens, completion_tokens,
         thinking_tokens, total_tokens, estimated_cost_usd::text, model, status, error_message, provider,
         provider_label, created_at"
    };
}

pub async fn list(State(app): State<Shared>, User(user): User, Path(project): Path<String>, asked: Asked) -> Answer {
    open_project(&app, &project, user).await?;
    let number = |name: &str| asked.get(name).and_then(|text| whole_number(text)).filter(|number| *number >= 0);
    let limit = number("limit").unwrap_or(50).min(200);
    let status = asked.get("status").filter(|status| !status.is_empty());
    const QUERY: &str = concat!(
        "SELECT ", turn!(), " FROM chat_traces WHERE project_id = $1 AND ($2::text IS NULL OR status = $2)
         ORDER BY turn_started_at DESC LIMIT $3 OFFSET $4"
    );
    let values = params![&project, status.map(String::as_str), limit, number("offset").unwrap_or(0)];
    data(app.db.all(QUERY, values).await?)
}

/// With everything that happened in it.
pub async fn read(
    State(app): State<Shared>,
    User(user): User,
    Path((project, trace)): Path<(String, String)>,
) -> Answer {
    open_project(&app, &project, user).await?;
    const QUERY: &str = concat!(
        "SELECT ", turn!(), ", workspace_id, events, otel_trace_id, otel_root_span_id
         FROM chat_traces WHERE id = $1 AND project_id = $2"
    );
    match app.db.one(QUERY, params![trace.parse::<Uuid>().ok(), &project]).await? {
        Some(trace) => data(trace),
        None => fail(404, MISSING),
    }
}

pub async fn stats(State(app): State<Shared>, User(user): User, Path(project): Path<String>) -> Answer {
    open_project(&app, &project, user).await?;
    // Totals can be more than an int4 holds.
    const QUERY: &str = "
        SELECT count(*)::int AS total_traces,
          count(*) FILTER (WHERE status = 'completed')::int AS completed,
          count(*) FILTER (WHERE status = 'error')::int AS errors,
          count(*) FILTER (WHERE status = 'stalled')::int AS stalled,
          count(*) FILTER (WHERE status = 'aborted')::int AS aborted,
          avg(duration_ms)::int AS avg_duration_ms, avg(ttft_ms)::int AS avg_ttft_ms,
          sum(tool_call_count)::float8 AS total_tool_calls, sum(auto_continue_count)::float8 AS total_auto_continues,
          sum(total_tokens)::float8 AS total_tokens, round(sum(estimated_cost_usd), 4)::text AS total_cost_usd,
          round(avg(tool_call_count), 1)::text AS avg_tools_per_turn, max(duration_ms) AS max_duration_ms,
          min(turn_started_at) AS first_trace, max(turn_started_at) AS last_trace
        FROM chat_traces WHERE project_id = $1";
    data(app.db.one(QUERY, params![&project]).await?.unwrap_or_default())
}

/// Admins see everything, so what they looked at is recorded.
async fn record(app: &Shared, admin: Uuid, client: &Client, trace: Option<&str>, workspace: Option<&str>) {
    const QUERY: &str = "
        INSERT INTO trace_view_audit
          (viewer_id, viewer_email, viewer_role, trace_id, workspace_id, reason, client_ip, user_agent)
        SELECT id, email, 'platform_admin', $2, $3, $4, $5::inet, $6 FROM users WHERE id = $1";
    let reason = if trace.is_some() { "detail_view" } else { "search" };
    let values = params![admin, trace, workspace, reason, client.address.as_deref(), client.agent.as_deref()];
    if let Err(error) = app.db.all(QUERY, values).await {
        tracing::warn!("could not record who saw traces: {error:#}");
    }
}

macro_rules! trace {
    () => {
        "SELECT trace_id, started_at, ended_at, duration_ms, workspace_id, user_id, project_id, root_span_name,
           status, error_count, span_count, services FROM traces "
    };
}

pub async fn search(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    client: Client,
    asked: Asked,
) -> Answer {
    const QUERY: &str = concat!(
        trace!(),
        "WHERE ($1::uuid IS NULL OR user_id = $1) AND ($2::uuid IS NULL OR workspace_id = $2)
           AND ($3::uuid IS NULL OR project_id = $3) AND ($4::text IS NULL OR status = $4)
           AND ($5::timestamptz IS NULL OR started_at >= $5) AND ($6::timestamptz IS NULL OR started_at <= $6)
           AND ($7::text IS NULL OR root_span_name ILIKE '%' || $7 || '%')
         ORDER BY started_at DESC LIMIT $8"
    );
    let word = |name: &str| asked.get(name).map(String::as_str).filter(|text| !text.is_empty());
    let limit = asked.get("limit").and_then(|text| whole_number(text)).unwrap_or(100).clamp(1, 500);
    let workspace = word("workspace_id");
    let values = params![
        word("user_id"), workspace, word("project_id"), word("status"), word("from"), word("to"), word("q"), limit,
    ];
    let traces = match app.db.all(QUERY, values).await {
        Err(error) if is_misread(&error) => return fail(400, "Invalid id or time"),
        traces => traces?,
    };
    record(&app, me, &client, None, workspace).await;
    answer(200, json!({ "total": traces.len(), "traces": traces }))
}

pub async fn bundle(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    client: Client,
    Path(id): Path<String>,
) -> Answer {
    if id.len() < 16 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
        return fail(400, "Invalid trace_id");
    }
    let Some(trace) = app.db.one(concat!(trace!(), "WHERE trace_id = $1"), params![&id]).await? else {
        return fail(404, MISSING);
    };
    const SPANS: &str = "
        SELECT span_id, trace_id, parent_span_id, name, service, kind, started_at, ended_at, duration_ms,
          status_code, status_message, attributes, events, exception
        FROM spans WHERE trace_id = $1 ORDER BY started_at LIMIT 10000";
    const LOGS: &str = "
        SELECT id::text, ts, trace_id, span_id, service, level, message, attributes
        FROM trace_logs WHERE trace_id = $1 ORDER BY ts LIMIT 2000";
    const CHAT: &str = "
        SELECT id, project_id, user_id, session_id, created_at, otel_trace_id, otel_root_span_id
        FROM chat_traces WHERE otel_trace_id = $1 LIMIT 1";
    let spans = app.db.all(SPANS, params![&id]).await?;
    let logs = app.db.all(LOGS, params![&id]).await?;
    let chat = app.db.one(CHAT, params![&id]).await?;
    record(&app, me, &client, Some(&id), trace["workspace_id"].as_str()).await;
    answer(200, json!({ "trace": trace, "spans": spans, "logs": logs, "chat_trace": chat }))
}
