//! Connectors, used by the apps that users make and by what tools show in the
//! chat. Neither gets to see the credentials.

use std::{collections::HashSet, sync::LazyLock, time::Instant};

use axum::{
    body::Body,
    extract::{Path, State},
    http::header,
    response::IntoResponse,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::Url;
use rigo_common::db::Access;
use serde_json::{Value, json};
use tokio_util::io::ReaderStream;
use uuid::Uuid;

use super::{check_project, find_project, open_project};
use crate::{
    App, Shared,
    apps::{Caller, deny},
    files,
    http::{Answer, Failure, Json, User, answer, data, fail},
    integrations::find as service,
    limits::MAX_ARGUMENTS,
    mcp::access::{call, usable},
    params,
    zod::{Schema, is_uuid, object, text},
};

type Arguments = Json<MAX_ARGUMENTS>;

/// As in the names of tools that the AI knows.
fn plain(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect()
}

fn tools(connector: &Value) -> impl Iterator<Item = (&str, &Value)> {
    let tools = connector["tools"].as_array().into_iter().flatten();
    tools.filter_map(|tool| Some((tool["name"].as_str()?, tool)))
}

/// What it was called with, which may be nothing.
fn properties(body: Arguments) -> Value {
    let mut body = body.value().unwrap_or_default();
    Some(body["props"].take()).filter(Value::is_object).unwrap_or_else(|| json!({}))
}

fn said(result: &Value) -> String {
    let parts = result["content"].as_array().into_iter().flatten().filter(|part| part["type"] == "text");
    parts.filter_map(|part| part["text"].as_str()).collect::<Vec<_>>().join("\n")
}

pub async fn list_tools(State(app): State<Shared>, caller: Caller) -> Answer {
    let connectors = usable(&app, caller.workspace, caller.project, caller.user).await?;
    let tools: Vec<_> = connectors
        .iter()
        .flat_map(|connector| {
            let name = connector["name"].as_str().unwrap_or_default();
            tools(connector).map(move |(tool, about)| {
                let mut found = json!({
                    "fullName": format!("mcp_{}_{}", plain(name), plain(tool)), "connectorName": name, "toolName": tool,
                });
                if about["description"].is_string() {
                    found["description"] = about["description"].clone();
                }
                found
            })
        })
        .collect();
    answer(200, json!({ "tools": tools }))
}

/// The connector and the name of a tool. Apps say `mcp_<connector>_<tool>`, or
/// sometimes only its name.
fn resolve<'a>(connectors: &'a [Value], wanted: &str) -> Option<(&'a Value, String)> {
    let mut guess = None;
    for connector in connectors {
        let prefix = format!("mcp_{}_", plain(connector["name"].as_str().unwrap_or_default()));
        let Some(rest) = wanted.strip_prefix(&prefix) else { continue };
        if let Some((name, _)) = tools(connector).find(|(name, _)| plain(name) == rest) {
            return Some((connector, name.to_owned()));
        }
        // It may be newer than what is known of the server, which will say.
        guess.get_or_insert((connector, rest.to_owned()));
    }
    let short = plain(wanted);
    guess.or_else(|| {
        let mut all = connectors.iter().flat_map(|connector| tools(connector).map(move |(name, _)| (connector, name)));
        all.find(|(_, name)| *name == wanted || plain(name) == short).map(|(connector, name)| (connector, name.to_owned()))
    })
}

fn sign_in(connector: &Value) -> String {
    let name = connector["name"].as_str().unwrap_or_default();
    format!("{name} needs to be reconnected — sign in to load its data.")
}

pub async fn use_tool(State(app): State<Shared>, caller: Caller, Path(name): Path<String>, body: Arguments) -> Answer {
    let start = Instant::now();
    let note = async |status| caller.note(&app, "mcp", &name, status, start).await;
    if !caller.may_use(&name) {
        note("denied").await;
        return deny(403, "TOOL_NOT_ALLOWED", &format!("This API key is not authorized to call tool: {name}"));
    }
    if let Err(refused) = caller.count(&app) {
        note("denied").await;
        return Err(refused);
    }
    let connectors = usable(&app, caller.workspace, caller.project, caller.user).await?;
    let Some((connector, tool)) = resolve(&connectors, &name) else {
        note("denied").await;
        let why = format!("Could not resolve MCP tool: {name}. Ensure the connector is active.");
        return deny(404, "MCP_TOOL_NOT_FOUND", &why);
    };
    let result = call(&app, connector["id"].as_str().unwrap_or_default(), &tool, &properties(body)).await?;
    let (status, mut given) = match result {
        Ok(result) if result["isError"] == true => {
            let text = Some(said(&result)).filter(|text| !text.is_empty());
            let why = text.unwrap_or_else(|| "Tool returned an error".into());
            let error = json!({ "code": "MCP_TOOL_ERROR", "message": why });
            ("error", json!({ "success": false, "data": null, "error": error }))
        }
        Ok(result) => {
            let text = said(&result);
            let data = serde_json::from_str(&text).unwrap_or(Value::String(text));
            ("ok", json!({ "success": true, "data": data }))
        }
        Err(error) if error.status == Some(401) => {
            let mut why = json!({ "code": "AUTH_REQUIRED", "message": sign_in(connector) });
            if let Some(page) = error.page {
                why["loginUrl"] = page.into();
            }
            ("denied", json!({ "success": false, "data": null, "error": why }))
        }
        Err(error) => {
            note("error").await;
            return deny(500, "MCP_EXECUTION_ERROR", &error.reason);
        }
    };
    note(status).await;
    given["meta"] =
        json!({ "connectorName": connector["name"], "toolName": tool, "durationMs": start.elapsed().as_millis() as u64 });
    answer(200, given)
}

/// Services that are connected, for whoever asks.
async fn connected(app: &App, caller: &Caller, one: Option<&str>) -> Result<Vec<Value>, Failure> {
    const QUERY: &str = "
        SELECT DISTINCT integration_id AS id FROM integration_connections
        WHERE workspace_id = $1 AND status = 'active' AND ($4::text IS NULL OR integration_id = $4)
          AND (scope = 'workspace' OR scope = 'project' AND project_id = $2 OR user_id = $3)
        ORDER BY 1";
    Ok(app.db.all(QUERY, params![caller.workspace, caller.project, caller.user, one]).await?)
}

pub async fn list_services(State(app): State<Shared>, caller: Caller) -> Answer {
    let mut services = Vec::new();
    for row in connected(&app, &caller, None).await? {
        let id = row["id"].as_str().unwrap_or_default();
        let Some(about) = service(id) else { continue };
        let asked = app.gateway.ask("/internal/actions", &app.internal_secret, &json!({ "integration": id })).await;
        let actions = asked.unwrap_or_else(|error| {
            tracing::warn!("cannot list what {id} can do: {error}");
            json!([])
        });
        services.push(json!({ "id": id, "displayName": about["displayName"], "actions": actions }));
    }
    answer(200, json!({ "integrations": services }))
}

/// What a project says its app may do, if it says so.
fn allowed(app: &App, project: Uuid) -> Option<HashSet<String>> {
    let file = app.projects.join(project.to_string()).join(".doable/connector-allowlist.json");
    let known: Value = match std::fs::metadata(&file) {
        Err(_) => return None,
        // If it cannot be read, it allows nothing.
        Ok(about) if about.len() > 1024 * 1024 => Value::Null,
        Ok(_) => files::read(&file).and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default(),
    };
    let pairs = known["allow"].as_array().into_iter().flatten();
    Some(pairs.filter_map(|one| Some(format!("{}:{}", one["integration"].as_str()?, one["action"].as_str()?))).collect())
}

pub async fn use_service(
    State(app): State<Shared>,
    caller: Caller,
    Path((service, action)): Path<(String, String)>,
    body: Arguments,
) -> Answer {
    let start = Instant::now();
    let note = async |status| caller.note(&app, &service, &action, status, start).await;
    let name = format!("{service}:{action}");
    let refused = if !caller.may_use(&name) {
        deny(403, "TOOL_NOT_ALLOWED", &format!("This API key is not authorized to call: {name}"))
    } else if let Err(refused) = caller.count(&app) {
        Err(refused)
    } else if allowed(&app, caller.project).is_some_and(|names| !names.contains(&name)) {
        deny(403, "NOT_IN_ALLOWLIST", &format!("Action {name} not in allowlist"))
    } else if connected(&app, &caller, Some(&service)).await?.is_empty() {
        let why = format!("{service} is not connected. Connect it in Settings → Integrations.");
        deny(403, "INTEGRATION_NOT_CONNECTED", &why)
    } else {
        Ok(())
    };
    if let Err(refused) = refused {
        note("denied").await;
        return Err(refused);
    }
    // The code of the services is for Node.
    let asked = json!({
        "integrationId": service, "actionName": action, "props": properties(body),
        "userId": caller.user.map(|user| user.to_string()).unwrap_or_default(),
        "workspaceId": caller.workspace.to_string(), "projectId": caller.project.to_string(),
    });
    let mut result = match app.gateway.ask("/internal/action", &app.internal_secret, &asked).await {
        Ok(result) => result,
        Err(error) => {
            note("error").await;
            return deny(500, "EXECUTION_ERROR", &error);
        }
    };
    let success = result["success"] == true;
    note(if success { "ok" } else { "error" }).await;
    let mut given = json!({ "success": success, "data": if success { result["output"].take() } else { Value::Null } });
    if !success {
        let why = result["error"].as_str().unwrap_or("Action failed");
        given["error"] = json!({ "code": "EXECUTION_FAILED", "message": why });
    }
    given["meta"] =
        json!({ "integrationId": service, "actionName": action, "durationMs": start.elapsed().as_millis() as u64 });
    answer(200, given)
}

/// A file that a service made, such as a sound. Whoever has its address may get it.
pub async fn made(State(app): State<Shared>, Path(name): Path<String>) -> Answer {
    let known = name.split_once('.').filter(|(id, kind)| {
        let id = id.len() == 36 && id.bytes().all(|byte| byte.is_ascii_hexdigit() || byte == b'-');
        id && !kind.is_empty() && kind.bytes().all(|byte| byte.is_ascii_alphanumeric())
    });
    let Some((_, kind)) = known else { return fail(400, "Invalid filename") };
    let kind = match &*kind.to_ascii_lowercase() {
        "mp3" => "audio/mpeg",
        "mp4" => "audio/mp4",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "webm" => "audio/webm",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    };
    let Ok(file) = tokio::fs::File::open(app.made.join(&name)).await else { return fail(404, "File not found") };
    let headers = [
        (header::CONTENT_TYPE, kind.to_owned()),
        (header::CONTENT_LENGTH, file.metadata().await?.len().to_string()),
        (header::CACHE_CONTROL, "private, max-age=3600".to_owned()),
        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".to_owned()),
    ];
    Ok((headers, Body::from_stream(ReaderStream::new(file))).into_response())
}

async fn usable_in(app: &Shared, project: &str, user: Uuid) -> Result<Vec<Value>, Failure> {
    let workspace = find_project(app, project).await?.parse::<Uuid>()?;
    usable(app, workspace, check_project(project)?, Some(user)).await
}

pub async fn chat_tools(State(app): State<Shared>, User(user): User, Path(project): Path<String>) -> Answer {
    open_project(&app, &project, user).await?;
    let connectors = usable_in(&app, &project, user).await?;
    let shown = connectors.into_iter().map(|mut connector| {
        let tools = Some(connector["tools"].take()).filter(Value::is_array).unwrap_or_else(|| json!([]));
        json!({ "connectorId": connector["id"], "connectorName": connector["name"], "tools": tools })
    });
    data(shown.collect::<Vec<_>>())
}

static CALL: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("connectorId", text().min(1).max(200)),
        ("toolName", text().min(1).max(200)),
        ("params", Schema::Record.optional()),
    ])
});

/// For what tools show in the chat, which uses more of them.
pub async fn chat_call(
    State(app): State<Shared>,
    User(user): User,
    Path(project): Path<String>,
    body: Arguments,
) -> Answer {
    let access = open_project(&app, &project, user).await?;
    let body = body.validated(&CALL)?;
    let (id, tool) = (body["connectorId"].as_str().unwrap_or_default(), body["toolName"].as_str().unwrap_or_default());
    let connectors = usable_in(&app, &project, user).await?;
    let Some(connector) = connectors.iter().find(|connector| connector["id"] == id) else {
        const QUERY: &str = "
            SELECT 1 AS one FROM mcp_connectors c JOIN projects p ON p.workspace_id = c.workspace_id
            WHERE c.id = $1 AND p.id = $2 AND c.status <> 'active' AND (c.scope <> 'user' OR c.created_by = $3)";
        if is_uuid(id) && app.db.one(QUERY, params![id, &project, user]).await?.is_some() {
            return fail(400, "Connector is not active");
        }
        return fail(404, "Connector not found");
    };
    let arguments = Some(&body["params"]).filter(|given| given.is_object()).cloned().unwrap_or_else(|| json!({}));
    let mut result = match call(&app, id, tool, &arguments).await? {
        Ok(result) => result,
        Err(error) if error.status == Some(401) => {
            let mut body = json!({ "success": false, "code": "AUTH_REQUIRED", "error": sign_in(connector) });
            if let Some(page) = error.page {
                body["loginUrl"] = page.into();
            }
            return answer(200, body);
        }
        Err(error) => return answer(500, json!({ "success": false, "error": error.reason })),
    };
    if result["isError"] == true {
        let text = Some(said(&result)).filter(|text| !text.is_empty()).unwrap_or_else(|| "Tool error".into());
        return answer(200, json!({ "success": false, "error": text, "content": result["content"] }));
    }
    if matches!(access, Access::Edit)
        && matches!(tool, "generate_infographic" | "check_infographic_status")
        && let Err(error) = keep_picture(&app, check_project(&project)?, &mut result["content"]).await
    {
        tracing::warn!("cannot keep a picture for project {project}: {error}");
    }
    answer(200, json!({ "success": true, "content": result["content"] }))
}

/// The server of NotebookLM has a picture for some minutes, on this machine. It
/// goes into the project, so that its app can show it for good.
async fn keep_picture(app: &App, project: Uuid, content: &mut Value) -> Result<(), String> {
    let Some(parts) = content.as_array_mut() else { return Ok(()) };
    let bytes = parts.iter().find(|part| part["type"] == "image").and_then(|part| part["data"].as_str());
    let bytes = bytes.and_then(|data| STANDARD.decode(data).ok()).filter(|bytes| !bytes.is_empty());
    let Some(said) = parts.iter_mut().find(|part| part["type"] == "text" && part["text"].is_string()) else { return Ok(()) };
    let mut about: Value = serde_json::from_str(said["text"].as_str().unwrap_or_default()).unwrap_or_default();
    let (Some(job), Some(url)) = (about["job_id"].as_str(), about["image_url"].as_str()) else { return Ok(()) };
    if about["status"] != "completed" || url.starts_with('/') {
        return Ok(());
    }
    let is_name = |job: &str| (1..=200).contains(&job.len()) && job.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
    if !is_name(job) {
        return Err("not the name of a job".into());
    }
    let bytes = match bytes {
        Some(bytes) => bytes,
        None if Url::parse(url).is_ok_and(|url| url.path() == format!("/infographic-image/{job}")) => {
            app.notebooks.picture(job).await?
        }
        None => return Err("a picture of another server".into()),
    };
    let name = format!("infographics/{job}.jpg");
    files::write(&app.projects.join(project.to_string()), &format!("public/{name}"), bytes)?;
    // Without a slash at the start, also a preview finds it.
    about["image_url"] = name.into();
    said["text"] = about.to_string().into();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tools_are_found_by_what_apps_call_them() {
        let connectors = [
            json!({ "name": "My Mail", "tools": [{ "name": "send-all" }, { "name": "list" }] }),
            json!({ "name": "My", "tools": [{ "name": "mail_x" }] }),
            json!({ "name": "New", "tools": null }),
        ];
        let found = |name: &str| resolve(&connectors, name).map(|(connector, tool)| (connector["name"].as_str().unwrap(), tool));
        assert_eq!(found("mcp_my_mail_send_all"), Some(("My Mail", "send-all".into())));
        assert_eq!(found("mcp_my_mail_x"), Some(("My", "mail_x".into())), "both start like this");
        assert_eq!(found("mcp_new_thing"), Some(("New", "thing".into())));
        assert_eq!(found("Send_All"), Some(("My Mail", "send-all".into())));
        assert_eq!(found("list"), Some(("My Mail", "list".into())));
        assert_eq!(found("mcp_gone_x"), None);
    }
}
