//! The servers that show projects while they are edited. They run in Node; this
//! says who may start and stop them, and takes pictures of what they show.

use std::{
    collections::{BTreeMap, HashMap},
    convert::Infallible,
    sync::LazyLock,
    time::{Duration, Instant},
};

use axum::{
    extract::{Path, Query, State},
    response::{IntoResponse, Sse, sse::{Event, KeepAlive}},
};
use parking_lot::Mutex as Lock;
use rigo_agent::limits::MAX_ENGINES;
use serde_json::{Value, json};
use tokio::{fs, sync::Mutex, task::spawn_blocking, time::{sleep, timeout}};
use uuid::Uuid;

use super::{check_project, projects::{Found, find}, templates};
use crate::{
    Shared,
    db::array,
    git::Repository,
    http::{Answer, Failure, PlatformAdmin, User, answer, data, fail},
    limits::{MAX_PICTURES, RESTART_TIMEOUT},
    params, zod,
};

type One = Path<String>;

pub(crate) async fn node(app: &Shared, body: Value) -> Result<Value, String> {
    app.gateway.ask("/internal/preview", &app.internal_secret, &body).await
}

/// Where this program reaches the server of a project, if it runs.
pub(crate) async fn address(app: &Shared, project: Uuid) -> Result<Option<String>, Failure> {
    let found = node(app, json!({ "do": "find", "project": project.to_string() })).await?;
    Ok(found["port"].as_u64().map(|port| format!("http://127.0.0.1:{port}")))
}

async fn edit(app: &Shared, id: &str, user: Uuid) -> Result<Found, Failure> {
    let found = find(app, id, user).await?;
    if found.can_edit() { Ok(found) } else { fail(403, "You can only view this project") }
}

/// Starts it if it does not run: to see a project is enough for that.
pub async fn url(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    find(&app, &id, user).await?;
    let start = json!({ "do": "start", "project": check_project(&id)?.to_string(), "user": user.to_string() });
    match node(&app, start).await {
        Ok(server) => data(json!({ "url": server["url"], "running": !server["url"].is_null() })),
        Err(why) => answer(500, json!({
            "error": format!("Failed to start dev server: {why}"), "data": { "url": null, "running": false },
        })),
    }
}

/// Held while the files of a new project are written.
static WRITING: Mutex<()> = Mutex::const_new(());

/// Writes the files of a new project, if it has none yet. Their names, and
/// whether they show more than an empty project does.
pub(crate) async fn fill(app: &Shared, project: Uuid) -> Result<Option<(Vec<String>, bool)>, Failure> {
    let folder = app.projects.join(project.to_string());
    let _alone = WRITING.lock().await;
    if fs::try_exists(folder.join("package.json")).await? {
        return Ok(None);
    }
    const QUERY: &str = "
        SELECT framework_id,
          (SELECT coalesce(jsonb_object_agg(file_path, content), '{}') FROM project_files
           WHERE project_id = $1 AND file_path NOT LIKE '.doable/%') AS files
        FROM projects WHERE id = $1";
    let row = app.db.one(QUERY, params![project]).await?.unwrap_or_default();
    let own: BTreeMap<String, String> = serde_json::from_value(row["files"].clone())?;
    let mut files = BTreeMap::new();
    let whole = own.contains_key("package.json");
    if !whole {
        let blank = if row["framework_id"] == "nextjs-app" { "nextjs-blank" } else { "blank" };
        files = templates::files_for(templates::find(blank)?, None);
    }
    files.extend(own);
    let names = files.keys().cloned().collect();
    let into = folder.clone();
    spawn_blocking(move || templates::write(&into, &files)).await??;
    if let Err(error) = Repository::ensure(&folder).await {
        tracing::warn!("project {project} has no history: {error}");
    }
    Ok(Some((names, whole)))
}

/// Projects of which a picture will be taken.
static WAITING: Lock<Vec<Uuid>> = Lock::new(Vec::new());

/// Takes the first picture of a project, once its page had time to load.
pub(crate) fn picture_later(app: Shared, project: Uuid, after: Duration) {
    let mut waiting = WAITING.lock();
    if waiting.len() >= MAX_PICTURES || waiting.contains(&project) {
        return;
    }
    waiting.push(project);
    tokio::spawn(async move {
        sleep(after).await;
        let id = project.to_string();
        let taken = async {
            let Some(address) = address(&app, project).await? else { return Ok(false) };
            let url = format!("{address}/preview/{id}/");
            picture(&app, &id, json!({ "url": url, "retries": 2, "retryDelayMs": 5000, "triggeredBy": "auto" })).await
        };
        if let Err(error) = taken.await {
            tracing::warn!("cannot make a picture of project {id}: {error:?}");
        }
        WAITING.lock().retain(|waiting| *waiting != project);
    });
}

/// Makes a project ready to be shown: its files, what they need, and its server.
pub async fn scaffold(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    let found = find(&app, &id, user).await?;
    let project = check_project(&id)?;
    let files = fill(&app, project).await?;
    let start = json!({ "do": "start", "project": project.to_string(), "user": user.to_string() });
    let server = node(&app, start).await.unwrap_or_else(|error| {
        tracing::warn!("cannot start the server of project {project}: {error}");
        Value::Null
    });
    let worth = files.as_ref().is_none_or(|(_, whole)| *whole);
    if worth && !server["url"].is_null() && found.project["thumbnail_url"].is_null() {
        picture_later(app, project, Duration::from_secs(if files.is_some() { 8 } else { 5 }));
    }
    let mut shown = json!({
        "projectId": project.to_string(), "files": files.as_ref().map(|(names, _)| names), "previewUrl": server["url"], "devServerPort": server["port"],
    });
    if files.is_none() {
        shown["files"] = json!([]);
        shown["alreadyExists"] = true.into();
        return data(shown);
    }
    answer(201, json!({ "data": shown }))
}

/// What the server of a project and its builds say, from now on or from a number on.
pub async fn events(
    State(app): State<Shared>,
    User(user): User,
    Path(id): One,
    Query(query): Query<HashMap<String, String>>,
) -> Answer {
    find(&app, &id, user).await?;
    let after = match query.get("cursor").map(String::as_str) {
        Some("start") => Some(0),
        Some(number) => number.parse::<u64>().ok(),
        None => None,
    };
    let ask = json!({ "do": "events", "project": check_project(&id)?.to_string(), "after": after });
    let lines = app.gateway.listen("/internal/preview", &app.internal_secret, &ask).await?;
    let events = futures_util::stream::unfold(lines, |mut lines| async {
        let event = lines.next().await.ok()??;
        Some((Ok::<_, Infallible>(Event::default().data(event.to_string())), lines))
    });
    let events = Sse::new(events).keep_alive(KeepAlive::new().interval(Duration::from_secs(25)));
    Ok(([("x-accel-buffering", "no")], events).into_response())
}

pub async fn stop(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    edit(&app, &id, user).await?;
    node(&app, json!({ "do": "stop", "project": check_project(&id)?.to_string() })).await?;
    data(json!({ "stopped": true }))
}

pub async fn restart(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    edit(&app, &id, user).await?;
    let again = json!({ "do": "restart", "project": check_project(&id)?.to_string(), "user": user.to_string() });
    let server = timeout(RESTART_TIMEOUT, node(&app, again)).await;
    match server.unwrap_or_else(|_| Err("Dev server start timed out (60s)".into())) {
        Ok(server) if server["url"].is_null() => fail(400, "Project not scaffolded"),
        Ok(server) => data(json!({ "url": server["url"], "port": server["port"], "running": true })),
        Err(why) => fail(500, &format!("Failed to restart dev server: {why}")),
    }
}

/// Takes a picture of a project. Whether there is one now.
async fn picture(app: &Shared, project: &str, more: Value) -> Result<bool, Failure> {
    let mut body = json!({ "do": "picture", "project": project });
    if let (Some(body), Value::Object(more)) = (body.as_object_mut(), more) {
        body.extend(more);
    }
    if node(app, body).await?["taken"] != true {
        return Ok(false);
    }
    const QUERY: &str = "UPDATE projects SET thumbnail_url = $2, updated_at = now() WHERE id = $1";
    app.db.all(QUERY, params![project, format!("/thumbnails/{project}.png")]).await?;
    Ok(true)
}

pub async fn new_picture(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    edit(&app, &id, user).await?;
    let project = check_project(&id)?;
    let Some(address) = address(&app, project).await? else { return fail(400, "Project dev server is not running") };
    let project = project.to_string();
    let how = json!({
        "url": format!("{address}/preview/{project}/"), "retries": 2, "retryDelayMs": 3000, "triggeredBy": "regenerate",
    });
    if !picture(&app, &project, how).await? {
        return fail(500, "Failed to capture thumbnail — preview may have errors");
    }
    data(json!({ "success": true, "url": format!("/thumbnails/{project}.png") }))
}

/// Held while pictures of all projects are made.
static PICTURES: Mutex<()> = Mutex::const_new(());

/// Makes the pictures that are missing, one after the other.
pub async fn missing_pictures(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    let Ok(busy) = PICTURES.try_lock() else { return fail(409, "Thumbnails are already being generated") };
    let projects = app.db.all("SELECT id FROM projects WHERE deleted_at IS NULL ORDER BY updated_at DESC", &[]).await?;
    let total = projects.len();
    let mut missing = Vec::new();
    for mut project in projects {
        let Value::String(id) = project["id"].take() else { continue };
        if !fs::try_exists(app.thumbnails.join(format!("{id}.png"))).await.unwrap_or(false) {
            missing.push(id);
        }
    }
    let count = missing.len();
    if count == 0 {
        let message = "All projects already have thumbnails";
        return data(json!({ "total": total, "missing": 0, "queued": 0, "message": message }));
    }
    tokio::spawn(async move {
        let _busy = busy;
        for project in &missing {
            let how = json!({ "retries": 3, "retryDelayMs": 5000, "triggeredBy": "admin" });
            if let Err(error) = picture(&app, project, how).await {
                tracing::warn!("cannot make a picture of project {project}: {error:?}");
            }
        }
    });
    let message = format!("Generating {count} missing thumbnails in background");
    data(json!({ "total": total, "missing": count, "queued": count, "message": message }))
}

/// The bytes of memory that a process holds.
async fn memory(process: &Value) -> Option<i64> {
    let text = fs::read_to_string(format!("/proc/{}/status", process.as_u64()?)).await.ok()?;
    let line = text.lines().find_map(|line| line.strip_prefix("VmRSS:"))?;
    Some(line.trim().strip_suffix("kB")?.trim().parse::<i64>().ok()? * 1024)
}

pub async fn servers(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    let Value::Array(mut servers) = node(&app, json!({ "do": "list" })).await? else { return Err("no list".into()) };
    if servers.is_empty() {
        return data(json!({ "servers": [], "summary": { "total": 0, "alive": 0, "ready": 0 } }));
    }
    let ids: Vec<_> = servers.iter().filter_map(|server| server["projectId"].as_str().map(str::to_owned)).collect();
    const QUERY: &str = r#"
        SELECT p.id, p.name AS "projectName", p.slug AS "projectSlug", w.name AS "workspaceName",
          u.email AS "ownerEmail", p.framework_id AS "frameworkId"
        FROM projects p JOIN workspaces w ON w.id = p.workspace_id LEFT JOIN users u ON u.id = w.owner_id
        WHERE p.id = ANY($1::text[]::uuid[])"#;
    let projects = app.db.all(QUERY, params![array(&ids)]).await?;
    let mut total = 0;
    for server in &mut servers {
        let project = projects.iter().find(|project| project["id"] == server["projectId"]).unwrap_or(&Value::Null);
        let or = |name: &str, or: &str| project[name].as_str().unwrap_or(or).to_owned();
        let used = memory(&server["pid"]).await;
        total += used.unwrap_or(0);
        server["listenAddr"] = format!("127.0.0.1:{}", server["port"]).into();
        server["memoryBytes"] = used.into();
        server["projectName"] = or("projectName", "(unknown — project deleted?)").into();
        server["projectSlug"] = or("projectSlug", "—").into();
        server["workspaceName"] = or("workspaceName", "—").into();
        server["ownerEmail"] = project["ownerEmail"].clone();
        server["frameworkId"] = or("frameworkId", "—").into();
    }
    let count = |name: &str| servers.iter().filter(|server| server[name] == true).count();
    let summary = json!({
        "total": servers.len(), "alive": count("alive"), "ready": count("ready"), "totalMemoryBytes": total,
    });
    data(json!({ "servers": servers, "summary": summary }))
}

pub async fn kill(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, Path(id): One) -> Answer {
    match node(&app, json!({ "do": "stop", "project": check_project(&id)?.to_string() })).await {
        Ok(_) => answer(200, json!({ "ok": true, "projectId": id })),
        Err(reason) => answer(500, json!({ "ok": false, "reason": reason })),
    }
}

/// The programs that think for projects.
pub async fn engines(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    let running = app.ai.engines.status();
    // Some are not of a project.
    let ids: Vec<_> = running.iter().map(|one| one.project_id.clone()).filter(|id| zod::is_uuid(id)).collect();
    let names = app.db.all("SELECT id, name FROM projects WHERE id = ANY($1::text[]::uuid[])", params![array(&ids)]).await?;
    let turns = app.turns.all();
    let engines: Vec<_> = running.iter().map(|one| {
        let mut shown = json!(one);
        let name = names.iter().find(|project| project["id"] == *one.project_id).map(|project| &project["name"]);
        shown["projectName"] = name.cloned().unwrap_or_default();
        let turns = turns.iter().filter(|(project, _)| project.to_string() == one.project_id);
        shown["chatSessions"] = turns.map(|(project, turn)| json!({
            "sessionKey": project.to_string(), "projectId": project.to_string(), "sessionId": turn.id.to_string(), "isVisualEdit": turn.mode == "visual-edit",
            "active": true, "mode": turn.mode, "startedAt": turn.trace.began().timestamp_millis(),
        })).collect();
        shown
    }).collect();
    // Memory of this program, in bytes; it has no heap of another kind.
    let memory = fs::read_to_string("/proc/self/statm").await.unwrap_or_default();
    let pages = |at| memory.split(' ').nth(at).and_then(|pages| pages.parse::<u64>().ok()).unwrap_or(0) * 4096;
    data(json!({
        "engines": engines, "poolSize": engines.len(), "maxEngines": MAX_ENGINES,
        "processMemory": { "rss": pages(1), "heapUsed": pages(5), "heapTotal": pages(5), "external": 0 },
        "uptime": START.elapsed().as_secs_f64(),
    }))
}

static START: LazyLock<Instant> = LazyLock::new(Instant::now);

pub async fn stop_engine(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, Path(id): One) -> Answer {
    if let Ok(project) = check_project(&id) {
        app.turns.stop(project).await;
    }
    app.ai.engines.evict(&id).await;
    data(json!({ "projectId": id, "terminated": true }))
}

pub async fn stop_engines(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    let count = app.ai.engines.status().len();
    app.turns.stop_all().await;
    app.ai.engines.stop_all().await;
    data(json!({ "terminated": count }))
}
