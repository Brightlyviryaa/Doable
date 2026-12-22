//! For admins of the platform: what users and the AI said to each other, and
//! what admins did. Reading it is recorded too.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use rigo_common::db::Error;
use serde_json::{Value, json};
use uuid::Uuid;

use super::whole_number;
use crate::{
    Shared,
    audit::{Client, Target, record},
    db::is_misread,
    http::{Answer, Failure, PlatformAdmin, answer, fail},
    limits::MAX_TRANSCRIPT,
    params,
};

type Asked = Query<HashMap<String, String>>;

/// What was asked for, without what is empty.
fn words<'a, const COUNT: usize>(asked: &'a Asked, names: [&str; COUNT]) -> [Option<&'a str>; COUNT] {
    names.map(|name| asked.get(name).map(String::as_str).filter(|text| !text.is_empty()))
}

fn limit(asked: &Asked, usual: i64) -> i64 {
    asked.get("limit").and_then(|text| whole_number(text)).unwrap_or(usual).clamp(1, 500)
}

fn read<T>(result: Result<T, Error>) -> Result<T, Failure> {
    match result {
        Err(error) if is_misread(&error) => fail(400, "Invalid id or time"),
        result => Ok(result?),
    }
}

fn id(text: Option<&str>) -> Option<Uuid> {
    text.and_then(|text| text.parse().ok())
}

macro_rules! session {
    () => {
        "s.id AS session_id, s.project_id, p.name AS project_name, p.workspace_id, w.name AS workspace_name,
         s.user_id::text AS user_id, u.email AS user_email, u.display_name AS user_display_name, s.mode::text AS mode,
         s.created_at, s.updated_at "
    };
}

macro_rules! joined {
    () => {
        " LEFT JOIN projects p ON p.id::text = s.project_id LEFT JOIN workspaces w ON w.id = p.workspace_id
          LEFT JOIN users u ON u.id::text = s.user_id "
    };
}

pub async fn conversations(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    client: Client,
    asked: Asked,
) -> Answer {
    // Only what is on the page is counted and decrypted.
    const QUERY: &str = concat!(
        "WITH page AS (
           SELECT s.*, last.at FROM ai_sessions s
           LEFT JOIN projects p ON p.id::text = s.project_id
           LEFT JOIN LATERAL (SELECT max(created_at) AS at FROM ai_messages WHERE session_id = s.id) last ON true
           WHERE ($1::text IS NULL OR s.user_id = $1) AND ($2::uuid IS NULL OR p.workspace_id = $2)
             AND ($3::text IS NULL OR s.project_id = $3) AND ($4::timestamptz IS NULL OR s.updated_at >= $4)
             AND ($5::timestamptz IS NULL OR s.updated_at <= $5)
             AND ($6::text IS NULL OR EXISTS (
               SELECT FROM ai_messages m WHERE m.session_id = s.id
                 AND coalesce(m.content, pgp_sym_decrypt(m.encrypted_content::bytea, $8)) ILIKE '%' || $6 || '%'))
           ORDER BY coalesce(last.at, s.updated_at) DESC, s.id LIMIT $7
         )
         SELECT ",
        session!(),
        ", (SELECT count(*)::int FROM ai_messages WHERE session_id = s.id) AS message_count, s.at AS last_message_at,
           said.by_user AS last_user_excerpt, said.by_assistant AS last_assistant_excerpt
         FROM page s",
        joined!(),
        "LEFT JOIN LATERAL (
           SELECT max(text) FILTER (WHERE role = 'user') AS by_user,
             max(text) FILTER (WHERE role = 'assistant') AS by_assistant
           FROM (
             SELECT DISTINCT ON (role) role::text AS role,
               left(coalesce(content, pgp_sym_decrypt(encrypted_content::bytea, $8)), 280) AS text
             FROM ai_messages WHERE session_id = s.id AND role IN ('user', 'assistant')
             ORDER BY role, created_at DESC, id
           ) latest
         ) said ON true
         ORDER BY coalesce(s.at, s.updated_at) DESC, s.id"
    );
    let [user, workspace, project, from, to, q] =
        words(&asked, ["user_id", "workspace_id", "project_id", "from", "to", "q"]);
    let limit = limit(&asked, 50);
    let values = params![user, workspace, project, from, to, q, limit, &app.vault.passphrase];
    let rows = read(app.db.all(QUERY, values).await)?;
    let target = Target::Of(None, id(user), id(workspace), id(project));
    let details = json!({
        "filters": {
            "user_id": user, "workspace_id": workspace, "project_id": project, "from": from, "to": to, "q": q,
        },
        "result_count": rows.len(), "limit": limit,
    });
    record(&app, me, &client, "audit.conversations.search", target, &details).await;
    answer(200, json!({ "total": rows.len(), "conversations": rows, "limit": limit }))
}

pub async fn conversation(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    client: Client,
    Path(key): Path<String>,
) -> Answer {
    const SESSION: &str = concat!("SELECT ", session!(), "FROM ai_sessions s", joined!(), "WHERE s.id = $1");
    let number = key.parse::<Uuid>().ok();
    let Some(session) = app.db.one(SESSION, params![number]).await? else { return fail(404, "Session not found") };
    const QUERY: &str = "
        SELECT * FROM (
          SELECT id, role::text AS role, coalesce(content, pgp_sym_decrypt(encrypted_content::bytea, $2)) AS content,
            tool_calls, tool_actions, thinking_content, had_tool_calls, version_sha,
            sent_by_user_id::text AS sent_by_user_id, display_name, user_color, created_at
          FROM ai_messages WHERE session_id = $1 ORDER BY created_at DESC, id DESC LIMIT $3
        ) latest ORDER BY created_at, id";
    let messages = app.db.all(QUERY, params![number, &app.vault.passphrase, MAX_TRANSCRIPT]).await?;
    let of = |name: &str| session[name].as_str().and_then(|text| text.parse().ok());
    let target = Target::Of(Some(("session", &key)), of("user_id"), of("workspace_id"), of("project_id"));
    let details = json!({ "message_count": messages.len() });
    record(&app, me, &client, "audit.conversation.view", target, &details).await;
    answer(200, json!({ "session": session, "messages": messages }))
}

pub async fn messages(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    client: Client,
    asked: Asked,
) -> Answer {
    let [q, role, user, workspace, from, to] = words(&asked, ["q", "role", "user_id", "workspace_id", "from", "to"]);
    let limit = limit(&asked, 100);
    if q.is_none_or(|q| q.encode_utf16().count() < 2) {
        return fail(400, "Query parameter `q` is required (min 2 chars)");
    }
    const QUERY: &str = "
        SELECT m.id, m.session_id::text AS session_id, m.role::text AS role, left(m.text, 400) AS excerpt, m.created_at,
          s.user_id::text AS user_id, u.email AS user_email, s.project_id::text AS project_id, p.name AS project_name,
          p.workspace_id::text AS workspace_id
        FROM (
          SELECT *, coalesce(content, pgp_sym_decrypt(encrypted_content::bytea, $8)) AS text FROM ai_messages
          WHERE ($2::text IS NULL OR role::text = $2) AND ($5::timestamptz IS NULL OR created_at >= $5)
            AND ($6::timestamptz IS NULL OR created_at <= $6)
        ) m JOIN ai_sessions s ON s.id = m.session_id
        LEFT JOIN projects p ON p.id::text = s.project_id LEFT JOIN users u ON u.id::text = s.user_id
        WHERE m.text ILIKE '%' || $1 || '%' AND ($3::text IS NULL OR s.user_id = $3)
          AND ($4::uuid IS NULL OR p.workspace_id = $4)
        ORDER BY m.created_at DESC, m.id LIMIT $7";
    let values = params![q, role, user, workspace, from, to, limit, &app.vault.passphrase];
    let rows = read(app.db.all(QUERY, values).await)?;
    let target = Target::Of(None, id(user), id(workspace), None);
    let details = json!({
        "filters": { "q": q, "role": role, "user_id": user, "workspace_id": workspace, "from": from, "to": to },
        "result_count": rows.len(), "limit": limit,
    });
    record(&app, me, &client, "audit.messages.search", target, &details).await;
    answer(200, json!({ "total": rows.len(), "messages": rows, "limit": limit }))
}

pub async fn actions(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    client: Client,
    asked: Asked,
) -> Answer {
    const QUERY: &str = "
        SELECT a.id::text AS id, a.ts, a.actor_id, a.actor_email, a.actor_role, a.action, a.resource_type,
          a.resource_id, a.target_user_id, a.target_workspace_id, a.target_project_id, a.details,
          a.client_ip::text AS client_ip, a.user_agent, u.display_name AS actor_display_name
        FROM admin_audit_log a LEFT JOIN users u ON u.id = a.actor_id
        WHERE ($1::uuid IS NULL OR a.actor_id = $1) AND ($2::text IS NULL OR a.action = $2)
          AND ($3::uuid IS NULL OR a.target_user_id = $3) AND ($4::uuid IS NULL OR a.target_workspace_id = $4)
          AND ($5::timestamptz IS NULL OR a.ts >= $5) AND ($6::timestamptz IS NULL OR a.ts <= $6)
        ORDER BY a.ts DESC, a.id DESC LIMIT $7";
    let [actor, action, user, workspace, from, to] =
        words(&asked, ["actor_id", "action", "target_user_id", "target_workspace_id", "from", "to"]);
    let limit = limit(&asked, 100);
    let rows = read(app.db.all(QUERY, params![actor, action, user, workspace, from, to, limit]).await)?;
    let details = json!({
        "filters": {
            "actor_id": actor, "action": action, "target_user_id": user, "target_workspace_id": workspace,
            "from": from, "to": to,
        },
        "result_count": rows.len(),
    });
    record(&app, me, &client, "audit.actions.search", Target::Everything, &details).await;
    answer(200, json!({ "total": rows.len(), "actions": rows, "limit": limit }))
}

pub async fn stats(State(app): State<Shared>, PlatformAdmin(me): PlatformAdmin, client: Client) -> Answer {
    const QUERY: &str = "
        SELECT (SELECT count(*)::int FROM ai_sessions) AS total_sessions,
          (SELECT count(*)::int FROM ai_messages) AS total_messages,
          (SELECT count(DISTINCT user_id)::int FROM ai_sessions) AS total_users,
          (SELECT count(*)::int FROM ai_messages WHERE created_at >= now() - interval '1 day') AS messages_24h,
          (SELECT count(*)::int FROM ai_messages WHERE created_at >= now() - interval '7 days') AS messages_7d,
          (SELECT count(*)::int FROM ai_sessions WHERE updated_at >= now() - interval '1 day') AS sessions_24h";
    let stats = app.db.one(QUERY, &[]).await?;
    record(&app, me, &client, "audit.stats.view", Target::Everything, &Value::Null).await;
    answer(200, stats.unwrap_or_default())
}
