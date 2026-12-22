//! For admins of the platform: all projects, what they talked about with the
//! AI, and the servers of those that are published.

use std::{
    collections::HashMap,
    io::{Read, Seek, SeekFrom},
    sync::LazyLock,
};

use axum::extract::{Path, Query, State};
use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{Value, json};
use tokio::{fs, task::spawn_blocking, time::sleep};
use uuid::Uuid;

use super::whole_number;
use crate::{
    Shared,
    audit::{Client, Target, record},
    db::iso,
    http::{Answer, Failure, PlatformAdmin, answer, data, fail, refuse},
    limits::{CPU_SAMPLE, MAX_INSTANCES, SYSTEM_TIMEOUT},
    params, redact,
    run::{Output, run},
};

type Asked = Query<HashMap<String, String>>;
type One = Path<String>;

fn number(asked: &Asked, name: &str) -> Option<i64> {
    asked.get(name).and_then(|text| whole_number(text))
}

/// Text to look for, not too long.
fn word(asked: &Asked, name: &str) -> String {
    asked.get(name).map(|text| text.chars().take(200).collect()).unwrap_or_default()
}

/// The projects in `page`, as they are shown.
macro_rules! shown {
    () => {
        r#"
        SELECT page.id AS "projectId", page.name AS "projectName", page.slug AS "projectSlug",
          page.framework_id AS "frameworkId", page.status, page.visibility,
          w.id AS "workspaceId", w.name AS "workspaceName", u.email AS "ownerEmail",
          runtime.state AS "runtimeState", runtime.runtime_kind AS "runtimeKind", runtime.listen_addr AS "listenAddr",
          (SELECT count(*)::int FROM ai_sessions WHERE project_id = page.id::text) AS "sessionsCount",
          (SELECT count(*)::int FROM ai_messages m JOIN ai_sessions s ON s.id = m.session_id
            WHERE s.project_id = page.id::text) AS "messagesCount",
          page.created_at AS "createdAt", page.updated_at AS "updatedAt",
          left('doable-' || page.slug, 32) AS "sandboxUser"
        FROM page JOIN workspaces w ON w.id = page.workspace_id
        LEFT JOIN users u ON u.id = w.owner_id
        LEFT JOIN project_runtime runtime ON runtime.project_id = page.id "#
    };
}

pub async fn list(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, asked: Asked) -> Answer {
    let search = if asked.contains_key("q") { word(&asked, "q") } else { word(&asked, "search") };
    let page = number(&asked, "page").unwrap_or(1).clamp(1, 1_000_000);
    let per = number(&asked, "per").or_else(|| number(&asked, "limit")).filter(|per| *per != 0);
    let per = per.unwrap_or(100).clamp(1, 500);
    let offset = number(&asked, "offset").unwrap_or(0).max((page - 1) * per);
    let sort = word(&asked, "sort");
    let sort = if ["name", "status", "created_at"].contains(&sort.as_str()) { &sort } else { "updated_at" };
    let ascending = word(&asked, "dir").eq_ignore_ascii_case("asc");
    macro_rules! found {
        () => {
            "FROM projects p JOIN workspaces w ON w.id = p.workspace_id LEFT JOIN users u ON u.id = w.owner_id
             WHERE p.deleted_at IS NULL AND ($1 = '' OR p.name ILIKE '%' || $1 || '%' OR p.slug ILIKE '%' || $1 || '%'
               OR w.name ILIKE '%' || $1 || '%' OR u.email ILIKE '%' || $1 || '%'
               OR p.framework_id ILIKE '%' || $1 || '%') "
        };
    }
    // Only what is on the page is counted and joined.
    const QUERY: &str = concat!(
        "WITH page AS (
           SELECT p.*, row_number() OVER (ORDER BY
             CASE WHEN $2 = 'name' AND $3 THEN p.name END, CASE WHEN $2 = 'name' THEN p.name END DESC,
             CASE WHEN $2 = 'status' AND $3 THEN p.status END, CASE WHEN $2 = 'status' THEN p.status END DESC,
             CASE WHEN $3 THEN CASE $2 WHEN 'created_at' THEN p.created_at ELSE p.updated_at END END,
             CASE $2 WHEN 'created_at' THEN p.created_at ELSE p.updated_at END DESC, p.id) AS place ",
        found!(),
        "ORDER BY place LIMIT $4 OFFSET $5)",
        shown!(),
        "ORDER BY place"
    );
    const TOTAL: &str = concat!("SELECT count(*)::int AS total ", found!());
    let mut projects = app.db.all(QUERY, params![&search, sort, ascending, per, offset]).await?;
    let total = app.db.one(TOTAL, params![&search]).await?;
    for project in &mut projects {
        project.as_object_mut().map(|project| project.remove("workspaceId"));
    }
    let total = total.unwrap_or_default()["total"].as_i64().unwrap_or(0);
    data(json!({
        "projects": projects, "total": total, "limit": per, "offset": offset, "page": page,
        "meta": { "total": total, "page": page, "per": per, "pages": (total + per - 1) / per },
    }))
}

pub async fn read(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, Path(id): One) -> Answer {
    const QUERY: &str = concat!("WITH page AS (SELECT * FROM projects WHERE id = $1 AND deleted_at IS NULL)", shown!());
    match app.db.one(QUERY, params![id.parse::<Uuid>().ok()]).await? {
        Some(project) => data(project),
        None => fail(404, "Project not found"),
    }
}

pub async fn chats(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    client: Client,
    asked: Asked,
) -> Answer {
    let [search, email, project, mode] = ["search", "userEmail", "projectId", "mode"].map(|name| word(&asked, name));
    let limit = number(&asked, "limit").filter(|limit| *limit != 0).unwrap_or(50).clamp(1, 200);
    let offset = number(&asked, "offset").unwrap_or(0).max(0);
    let details = json!({
        "search": search, "userEmail": email, "projectId": project, "mode": mode, "limit": limit, "offset": offset,
    });
    record(&app, me, &client, "list_chat_sessions", Target::Everything, &details).await;
    macro_rules! found {
        () => {
            "FROM ai_sessions s
             LEFT JOIN users u ON u.id::text = s.user_id LEFT JOIN projects p ON p.id::text = s.project_id
             WHERE ($1 = '' OR p.name ILIKE '%' || $1 || '%' OR u.email ILIKE '%' || $1 || '%')
               AND ($2 = '' OR u.email = $2) AND ($3 = '' OR s.project_id = $3) AND ($4 = '' OR s.mode::text = $4) "
        };
    }
    const QUERY: &str = concat!(
        "WITH found AS (
           SELECT s.*, u.email, p.name, p.slug,
             (SELECT max(created_at) FROM ai_messages WHERE session_id = s.id) AS last ",
        found!(),
        r#"ORDER BY coalesce((SELECT max(created_at) FROM ai_messages WHERE session_id = s.id), s.created_at) DESC, s.id
           LIMIT $5 OFFSET $6
         )
         SELECT id AS "sessionId", user_id AS "userId", email AS "userEmail", project_id AS "projectId",
           name AS "projectName", slug AS "projectSlug", mode::text AS mode, copilot_session_id AS "copilotSessionId",
           (SELECT count(*)::int FROM ai_messages WHERE session_id = found.id) AS "messageCount",
           last AS "lastMessageAt", created_at AS "createdAt", updated_at AS "updatedAt"
         FROM found ORDER BY coalesce(last, created_at) DESC, id"#
    );
    const TOTAL: &str = concat!("SELECT count(*)::int AS total ", found!());
    let sessions = app.db.all(QUERY, params![&search, &email, &project, &mode, limit, offset]).await?;
    let total = app.db.one(TOTAL, params![&search, &email, &project, &mode]).await?;
    let total = &total.unwrap_or_default()["total"];
    data(json!({ "sessions": sessions, "total": total, "limit": limit, "offset": offset }))
}

/// Who reads what others wrote is recorded, and secrets in it are not shown.
pub async fn messages(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    client: Client,
    Path(id): One,
) -> Answer {
    const SESSION: &str = r#"
        SELECT s.id AS "sessionId", s.user_id AS "userId", u.email AS "userEmail", s.project_id AS "projectId",
          p.name AS "projectName", p.slug AS "projectSlug", s.mode::text AS mode, s.created_at AS "createdAt"
        FROM ai_sessions s
        LEFT JOIN users u ON u.id::text = s.user_id LEFT JOIN projects p ON p.id::text = s.project_id
        WHERE s.id = $1"#;
    let key = id.parse::<Uuid>().ok();
    let Some(session) = app.db.one(SESSION, params![key]).await? else { return fail(404, "session not found") };
    let project = session["projectId"].as_str().and_then(|project| project.parse().ok());
    let details = json!({ "userId": session["userId"], "mode": session["mode"] });
    record(&app, me, &client, "view_chat_thread", Target::Session(&id, project), &details).await;

    const QUERY: &str = r#"
        SELECT id, role::text AS role, coalesce(content, pgp_sym_decrypt(encrypted_content::bytea, $2)) AS content,
          tool_calls AS "toolCalls", thinking_content AS "thinkingContent", had_tool_calls AS "hadToolCalls",
          display_name AS "displayName", created_at AS "createdAt"
        FROM ai_messages WHERE session_id = $1 ORDER BY created_at LIMIT 5000"#;
    let mut messages = app.db.all(QUERY, params![key, &app.vault.passphrase]).await?;
    for message in &mut messages {
        for field in ["content", "toolCalls", "thinkingContent"] {
            message[field] = redact::json(message[field].take());
        }
    }
    data(json!({
        "session": session, "messages": messages, "redacted": true,
        "note": "Message content is auto-redacted (secrets, JWTs, API keys, hex blobs). Every view is in \
                 admin_audit_log.",
    }))
}

pub async fn thumbnails(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, asked: Asked) -> Answer {
    const QUERY: &str = "
        SELECT log.id, log.project_id, log.project_name, log.status, log.preview_url, log.error_message,
          log.duration_ms, log.triggered_by, log.created_at, p.name AS current_project_name
        FROM thumbnail_logs log LEFT JOIN projects p ON p.id = log.project_id
        ORDER BY log.created_at DESC LIMIT $1";
    let limit = number(&asked, "limit").filter(|limit| *limit != 0).unwrap_or(50).clamp(1, 500);
    data(app.db.all(QUERY, params![limit]).await?)
}

/// Runs a program of the system, which belongs to no project.
pub(super) async fn system(program: &str, args: &[&str]) -> Result<Output, String> {
    run("/".as_ref(), program, args, SYSTEM_TIMEOUT).await
}

pub(super) fn error_of(output: Result<Output, String>) -> Result<String, String> {
    match output? {
        Output { ok: true, out, .. } => Ok(String::from_utf8_lossy(&out).into_owned()),
        Output { error, .. } => Err(error.chars().take(200).collect()),
    }
}

/// How servers are doing, by unit: whether they run, and since when.
async fn states(units: &[String]) -> HashMap<String, (&'static str, Option<i64>)> {
    if units.is_empty() {
        return HashMap::new();
    }
    let mut args = vec!["show", "--timestamp=unix", "--property=Id,ActiveState,ActiveEnterTimestamp", "--"];
    args.extend(units.iter().map(String::as_str));
    let text = match error_of(system("systemctl", &args).await) {
        Ok(text) => text,
        Err(error) => {
            tracing::debug!("cannot ask systemd: {error}");
            return HashMap::new();
        }
    };
    read_states(&text)
}

fn read_states(text: &str) -> HashMap<String, (&'static str, Option<i64>)> {
    let state = |block: &str| {
        let field = |name: &str| block.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix('='));
        let state = match field("ActiveState")? {
            "active" => "running",
            "inactive" => "stopped",
            "failed" => "failed",
            _ => "unknown",
        };
        let since = field("ActiveEnterTimestamp").and_then(|time| time.strip_prefix('@')?.parse::<i64>().ok());
        Some((field("Id")?.to_owned(), (state, since.filter(|since| *since > 0))))
    };
    text.split("\n\n").filter_map(state).collect()
}

/// Microseconds of processor time that each used so far.
async fn processor_times(units: &[String]) -> Vec<Option<f64>> {
    let mut times = Vec::with_capacity(units.len());
    for unit in units {
        let text = fs::read_to_string(format!("/sys/fs/cgroup/system.slice/{unit}/cpu.stat")).await;
        let used = text.ok().and_then(|text| {
            text.lines().find_map(|line| line.strip_prefix("usage_usec ")?.trim().parse::<f64>().ok())
        });
        times.push(used);
    }
    times
}

/// How the servers of projects are doing, by the names of the projects.
pub(super) async fn measure(names: &[String]) -> Vec<Value> {
    let units: Vec<_> = names.iter().map(|name| format!("doable-app@{}.service", name.replace('/', "-"))).collect();
    let states = states(&units).await;
    // One wait for all of them.
    let before = processor_times(&units).await;
    if before.iter().any(Option::is_some) {
        sleep(CPU_SAMPLE).await;
    }
    let after = processor_times(&units).await;
    let now = Utc::now().timestamp_millis();
    let mut measured = Vec::with_capacity(units.len());
    for (index, unit) in units.iter().enumerate() {
        let (state, since) = states.get(unit).copied().unwrap_or(("unknown", None));
        let memory = fs::read_to_string(format!("/sys/fs/cgroup/system.slice/{unit}/memory.current")).await;
        let processor = before[index].zip(after[index]).map(|(before, after)| {
            ((after - before) / CPU_SAMPLE.as_micros() as f64 * 100.0).clamp(0.0, 100.0)
        });
        measured.push(json!({
            "state": state, "uptimeMs": since.map(|since| now - since * 1000),
            "memoryBytes": memory.ok().and_then(|text| text.trim().parse::<i64>().ok()), "cpuPct": processor,
            "source": "cgroup",
        }));
    }
    measured
}

pub async fn instances(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    const QUERY: &str = r#"
        SELECT r.project_id AS "projectId", p.name AS "projectName", p.slug AS "projectSlug",
          w.id AS "workspaceId", w.name AS "workspaceName", u.email AS "ownerEmail",
          r.framework_id AS "frameworkId", r.runtime_kind AS "runtimeKind", r.listen_kind AS "listenKind",
          r.listen_addr AS "listenAddr", r.systemd_unit AS "systemdUnit",
          left('doable-' || p.slug, 32) AS "sandboxUser", r.state AS "dbState", r.fail_count AS "failCount",
          r.last_active_at AS "lastActiveAt", r.last_started_at AS "lastStartedAt"
        FROM project_runtime r JOIN projects p ON p.id = r.project_id JOIN workspaces w ON w.id = p.workspace_id
        LEFT JOIN users u ON u.id = w.owner_id
        ORDER BY CASE r.state WHEN 'running' THEN 0 WHEN 'starting' THEN 1 WHEN 'failed' THEN 2 ELSE 3 END,
          r.last_active_at DESC NULLS LAST, r.project_id
        LIMIT $1"#;
    let mut instances = app.db.all(QUERY, params![MAX_INSTANCES]).await?;
    let names: Vec<_> = instances.iter().map(|one| one["projectSlug"].as_str().unwrap_or_default().to_owned()).collect();
    let mut memory = 0;
    for (instance, measured) in instances.iter_mut().zip(measure(&names).await) {
        memory += measured["memoryBytes"].as_i64().unwrap_or(0);
        if let (Some(instance), Value::Object(measured)) = (instance.as_object_mut(), measured) {
            instance.extend(measured);
        }
    }
    let count = |state: &str| instances.iter().filter(|instance| instance["state"] == state).count();
    let summary = json!({
        "total": instances.len(), "running": count("running"), "failed": count("failed"), "stopped": count("stopped"),
        "totalMemoryBytes": memory,
    });
    data(json!({ "instances": instances, "summary": summary }))
}

async fn find_runtime(app: &Shared, project: Option<Uuid>) -> Result<Option<Value>, Failure> {
    const QUERY: &str = "
        SELECT p.slug, r.systemd_unit, r.runtime_kind, r.egress_hosts
        FROM project_runtime r JOIN projects p ON p.id = r.project_id WHERE p.id = $1";
    Ok(app.db.one(QUERY, params![project]).await?)
}

/// The unit of a server, if it has one.
fn unit(runtime: Option<&Value>) -> Option<&str> {
    runtime.and_then(|runtime| runtime["systemd_unit"].as_str()).filter(|unit| !unit.is_empty())
}

pub async fn stop(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, Path(id): One) -> Answer {
    let project = id.parse::<Uuid>().ok();
    let runtime = find_runtime(&app, project).await?;
    let Some(unit) = unit(runtime.as_ref()) else { return fail(404, "no runtime registered") };
    if runtime.as_ref().is_some_and(|runtime| runtime["runtime_kind"] != "process") {
        return fail(400, "static runtimes have no process to stop");
    }
    if let Err(error) = error_of(system("systemctl", &["stop", "--", unit]).await) {
        return refuse(500, json!({ "ok": false, "reason": format!("systemctl stop failed: {error}") }));
    }
    const QUERY: &str = "UPDATE project_runtime SET state = 'stopped', updated_at = now() WHERE project_id = $1";
    app.db.all(QUERY, params![project]).await?;
    answer(200, json!({ "ok": true }))
}

pub async fn logs(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    client: Client,
    Path(id): One,
    asked: Asked,
) -> Answer {
    let project = id.parse::<Uuid>().ok();
    let runtime = find_runtime(&app, project).await?;
    let Some((unit, project)) = unit(runtime.as_ref()).zip(project) else {
        return data(json!({ "lines": [], "note": "no runtime registered for this project" }));
    };
    let count = number(&asked, "lines").filter(|lines| *lines != 0).unwrap_or(200).clamp(1, 1000);
    let search = word(&asked, "search");
    let details =
        json!({ "systemdUnit": unit, "lines": count, "search": Some(&search).filter(|search| !search.is_empty()) });
    record(&app, me, &client, "view_project_logs", Target::Runtime(project), &details).await;

    let count = count.to_string();
    let args = ["-u", unit, "-n", &count, "--no-pager", "-o", "short-iso"];
    let text = match error_of(system("journalctl", &args).await) {
        Ok(text) => text,
        Err(error) => return data(json!({ "lines": [], "note": format!("journalctl failed: {error}") })),
    };
    let search = search.to_lowercase();
    let all: Vec<_> = text.lines().filter(|line| !line.is_empty()).collect();
    let found: Vec<_> =
        all.iter().filter(|line| line.to_lowercase().contains(&search)).map(|line| redact::text(line)).collect();
    data(json!({
        "lines": found, "systemdUnit": unit, "totalLines": all.len(), "filteredLines": found.len(), "redacted": true,
        "note": "Secrets auto-redacted (passwords, JWTs, API keys, hex blobs, DB URLs). SSH for raw logs.",
    }))
}

/// What the builds of all projects loaded last, from the log of the proxy.
fn loaded() -> std::io::Result<Vec<Value>> {
    const SIZE: u64 = 64 * 1024;
    let mut file = std::fs::File::open("/var/log/squid/access.log")?;
    let length = file.metadata()?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(SIZE)))?;
    let mut bytes = Vec::new();
    file.take(SIZE).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let mut entries: Vec<_> = text.lines().rev().filter_map(read_entry).take(100).collect();
    entries.reverse();
    Ok(entries)
}

/// `1714668000.123 234 10.0.0.5 TCP_MISS/200 1234 GET https://example.com/a …`
fn read_entry(line: &str) -> Option<Value> {
    let mut parts = line.split_whitespace();
    let time = parts.next()?.parse::<f64>().ok()?;
    let time = DateTime::<Utc>::from_timestamp_millis((time * 1000.0) as i64)?;
    let action = parts.nth(2)?;
    let bytes = parts.next()?.parse::<i64>().ok()?;
    let (method, url) = (parts.next()?, parts.next()?);
    Some(json!({ "timestamp": iso(time), "action": action, "method": method, "url": url, "bytes": bytes }))
}

pub async fn egress(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, Path(id): One) -> Answer {
    static REFUSED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new("(?i)denied|EPERM|EACCES|connection refused|outbound").expect("a constant")
    });
    let Some(runtime) = find_runtime(&app, id.parse().ok()).await? else {
        return fail(404, "no runtime row for project");
    };
    let (entries, note) = match spawn_blocking(loaded).await? {
        Ok(entries) => {
            let note = format!("last {} entries from Squid access log (build-time proxy, all projects)", entries.len());
            (entries, note)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let note = "Squid access log not found (build-time proxy disabled, or running on non-Linux host)";
            (Vec::new(), note.into())
        }
        Err(error) => (Vec::new(), format!("failed to read Squid log: {error}")),
    };
    let (refused, why) = match unit(Some(&runtime)) {
        None => (Vec::new(), "journalctl not available".into()),
        Some(unit) => {
            let args = ["-u", unit, "--since", "1 hour ago", "-n", "5000", "--no-pager", "-o", "short-iso", "-q"];
            match error_of(system("journalctl", &args).await) {
                Ok(text) => {
                    let lines = text.lines().rev().filter(|line| REFUSED.is_match(line)).take(50);
                    let mut lines: Vec<_> = lines.map(redact::text).collect();
                    lines.reverse();
                    let note = format!("{} potential egress-block lines in last hour", lines.len());
                    (lines, note)
                }
                Err(error) => (Vec::new(), format!("journalctl failed: {error}")),
            }
        }
    };
    data(json!({
        "projectSlug": runtime["slug"], "systemdUnit": runtime["systemd_unit"], "egressHosts": runtime["egress_hosts"],
        "buildProxy": {
            "enabled": std::env::var("BUILD_HTTP_PROXY").ok(), "recentEntries": entries, "note": note,
        },
        "egressDenials": { "recentEvents": refused, "note": why },
    }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn systemd_says_what_runs() {
        let text = "Id=a.service\nActiveState=active\nActiveEnterTimestamp=@1767225600\n\n\
                    Id=b.service\nActiveState=inactive\nActiveEnterTimestamp=\n\nActiveState=failed\n";
        let states = super::read_states(text);
        assert_eq!((states["a.service"], states["b.service"]), (("running", Some(1767225600)), ("stopped", None)));
        assert_eq!(states.len(), 2);
    }

    #[test]
    fn the_log_of_the_proxy_is_read() {
        let line = "1714668000.123    234 10.0.0.5 TCP_MISS/200 1234 GET https://example.com/a - HIER_DIRECT/1.2.3.4 text/html";
        let entry = json!({
            "timestamp": "2024-05-02T16:40:00.123Z", "action": "TCP_MISS/200", "method": "GET",
            "url": "https://example.com/a", "bytes": 1234,
        });
        assert_eq!(super::read_entry(line), Some(entry));
        assert_eq!(super::read_entry("4668000.123 234 10.0"), None);
    }
}
