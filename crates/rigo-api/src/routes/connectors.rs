//! Servers of the Model Context Protocol that a workspace, a project or a user
//! has.

use std::{collections::HashMap, sync::LazyLock};

use axum::{
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::IntoResponse,
};
use reqwest::Url;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{check_member, edit_project, find_project};
use crate::{
    App, Shared,
    http::{Answer, Failure, Json, User, answer, data, fail},
    mcp::{
        self,
        access::{self, Consent, Endpoints},
    },
    params,
    social::encode,
    zod::{Rule, Schema, is_uuid, list as list_of, object, one_of, text, uuid},
};

type Given = Query<HashMap<String, String>>;
type One = Path<(String, String)>;

/// All but what is secret.
macro_rules! select {
    ($rest:literal) => {
        concat!(
            "SELECT id, workspace_id, project_id, created_by, scope, name, description, transport_type, server_url,
               server_command, server_args, auth_type, status, capabilities_cache, last_connected_at, error_message,
               created_at, updated_at
             FROM mcp_connectors WHERE ",
            $rest
        )
    };
}

const NOT_FOUND: &str = "Connector not found";
const NO_ADMIN: &str = "Admin or owner role required";

fn check_id(name: &str, id: &str) -> Result<(), Failure> {
    if is_uuid(id) { Ok(()) } else { fail(400, &format!("Invalid {name}: must be a UUID")) }
}

async fn role(app: &Shared, workspace: &str, user: Uuid) -> Result<String, Failure> {
    const QUERY: &str = "SELECT role::text AS role FROM workspace_members WHERE workspace_id = $1 AND user_id = $2";
    if is_uuid(workspace)
        && let Some(member) = app.db.one(QUERY, params![workspace, user]).await?
    {
        return Ok(member["role"].as_str().unwrap_or_default().to_owned());
    }
    fail(403, "Not a member of this workspace")
}

fn is_admin(role: &str) -> bool {
    matches!(role, "owner" | "admin")
}

/// One that a user can see. What others added for themselves is only for them.
async fn find(app: &Shared, (workspace, id): &(String, String), user: Uuid) -> Result<Value, Failure> {
    check_id("workspaceId", workspace)?;
    check_id("id", id)?;
    check_member(app, workspace, user).await?;
    const QUERY: &str = select!("id = $1 AND workspace_id = $2 AND (scope <> 'user' OR created_by = $3)");
    match app.db.one(QUERY, params![id, workspace, user]).await? {
        Some(found) => Ok(found),
        None => fail(404, NOT_FOUND),
    }
}

/// Whether a user may change what a connector is for.
async fn may_change(
    app: &Shared,
    workspace: &str,
    scope: &str,
    project: Option<&str>,
    user: Uuid,
) -> Result<(), Failure> {
    let role = role(app, workspace, user).await?;
    match (scope, project) {
        ("workspace", _) if !is_admin(&role) => fail(403, NO_ADMIN),
        ("project", Some(project)) => {
            if find_project(app, project).await? != workspace {
                return fail(404, "Project not found");
            }
            edit_project(app, project, user).await
        }
        ("project", None) => fail(400, "projectId is required for a project"),
        _ => Ok(()),
    }
}

async fn find_to_change(app: &Shared, path: &(String, String), user: Uuid) -> Result<Value, Failure> {
    let found = find(app, path, user).await?;
    let scope = found["scope"].as_str().unwrap_or_default();
    may_change(app, &path.0, scope, found["project_id"].as_str(), user).await?;
    Ok(found)
}

/// Tells the Node API, which may still be connected.
async fn changed(app: &App, id: &str) {
    if let Err(error) = app.db.all("SELECT pg_notify('connector_changed', $1)::text AS told", params![id]).await {
        tracing::warn!("cannot tell that connector {id} changed: {error:#}");
    }
}

fn project(query: &HashMap<String, String>) -> Result<Option<&str>, Failure> {
    match query.get("projectId").filter(|id| !id.is_empty()) {
        Some(id) => check_id("projectId", id).map(|()| Some(id.as_str())),
        None => Ok(None),
    }
}

pub async fn list(
    State(app): State<Shared>,
    User(user): User,
    Path(workspace): Path<String>,
    Query(query): Given,
) -> Answer {
    // Each app has a database, which is shown once: that of the project, if one
    // is given.
    const QUERY: &str = select!(
        "workspace_id = $1 AND (scope <> 'user' OR created_by = $2)
           AND ($3::uuid IS NULL OR project_id IS NULL OR project_id = $3)
           AND (server_command IS DISTINCT FROM 'builtin:data' OR id = (
             SELECT id FROM mcp_connectors
             WHERE workspace_id = $1 AND server_command = 'builtin:data' AND ($3 IS NULL OR project_id = $3)
             ORDER BY created_at, id LIMIT 1))
         ORDER BY scope, name, id"
    );
    check_id("workspaceId", &workspace)?;
    let role = role(&app, &workspace, user).await?;
    let found = app.db.all(QUERY, params![&workspace, user, project(&query)?]).await?;
    answer(200, json!({ "data": found, "role": role }))
}

/// Those that the AI uses in a project.
pub async fn effective(
    State(app): State<Shared>,
    User(user): User,
    Path(workspace): Path<String>,
    Query(query): Given,
) -> Answer {
    const QUERY: &str = select!(
        "workspace_id = $1 AND status = 'active'
           AND (scope = 'workspace' OR scope = 'project' AND project_id = $2 OR scope = 'user' AND created_by = $3)
         ORDER BY scope, name, id"
    );
    check_member(&app, &workspace, user).await?;
    data(app.db.all(QUERY, params![&workspace, project(&query)?, user]).await?)
}

pub async fn read(State(app): State<Shared>, User(user): User, Path(path): One) -> Answer {
    data(find(&app, &path, user).await?)
}

const KINDS: &[&str] = &["none", "api_key", "oauth2", "bearer_token"];

fn url() -> Schema {
    text().rule(Rule::Url)
}

static NEW: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("scope", one_of(&["workspace", "project", "user"])),
        ("name", text().min(1).max(200)),
        ("description", text().max(1000).optional()),
        ("transportType", one_of(&["streamable_http", "http_sse", "stdio"])),
        ("serverUrl", url().optional()),
        ("serverCommand", text().optional()),
        ("serverArgs", list_of(text()).optional()),
        ("authType", one_of(KINDS).default("none")),
        ("projectId", uuid().optional()),
        ("credentials", Schema::Record.optional()),
        ("serverEnv", Schema::Texts.optional()),
    ])
});

/// Credentials go over the network, so only to where nobody can listen.
fn check_url(url: &str) -> Result<(), Failure> {
    let safe = Url::parse(url).is_ok_and(|url| {
        let here = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        url.scheme() == "https" || here && url.scheme() == "http"
    });
    if safe { Ok(()) } else { fail(400, "MCP server URL must use HTTPS") }
}

pub async fn create(
    State(app): State<Shared>,
    User(user): User,
    Path(workspace): Path<String>,
    body: Json,
) -> Answer {
    let body = body.validated(&NEW)?;
    let text = |name: &str| body[name].as_str();
    let scope = text("scope").unwrap_or_default();
    // It says so before anything is searched for.
    let role = role(&app, &workspace, user).await?;
    if scope == "workspace" && !is_admin(&role) {
        return fail(403, NO_ADMIN);
    }
    if body["transportType"] == "stdio" {
        let why = "stdio transport is not available for user-created connectors. Use an HTTP-based transport instead.";
        return fail(403, why);
    }
    let Some(url) = text("serverUrl") else { return fail(400, "serverUrl is required for HTTP transports") };
    check_url(url)?;
    may_change(&app, &workspace, scope, text("projectId"), user).await?;
    let new = New {
        workspace: &workspace,
        user,
        scope,
        project: text("projectId").filter(|_| scope == "project"),
        name: text("name").unwrap_or_default(),
        about: text("description"),
        transport: text("transportType").unwrap_or_default(),
        url,
        kind: text("authType").unwrap_or_default(),
        credentials: body.get("credentials"),
    };
    let row = add(&app, &new).await?;
    try_out(&app, &row);
    answer(201, json!({ "data": row }))
}

struct New<'a> {
    workspace: &'a str,
    user: Uuid,
    scope: &'a str,
    project: Option<&'a str>,
    name: &'a str,
    about: Option<&'a str>,
    transport: &'a str,
    url: &'a str,
    kind: &'a str,
    credentials: Option<&'a Value>,
}

/// Programs, and what is for them, are only added by this platform.
async fn add(app: &Shared, new: &New<'_>) -> Result<Value, Failure> {
    const QUERY: &str = "
        INSERT INTO mcp_connectors (workspace_id, created_by, scope, project_id, name, description, transport_type,
          server_url, auth_type, credentials_encrypted)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, pgp_sym_encrypt($10, $11)) RETURNING id";
    let credentials = new.credentials.map(Value::to_string);
    let values = params![
        new.workspace, new.user, new.scope, new.project, new.name, new.about, new.transport, new.url, new.kind,
        credentials, &app.vault.passphrase,
    ];
    let id = app.db.one(QUERY, values).await?.ok_or("nothing was saved")?;
    show(app, id["id"].as_str().unwrap_or_default()).await
}

async fn show(app: &Shared, id: &str) -> Result<Value, Failure> {
    const QUERY: &str = select!("id = $1");
    match app.db.one(QUERY, params![id]).await? {
        Some(row) => Ok(row),
        None => fail(404, NOT_FOUND),
    }
}

/// Finds the tools of a new one, unless too many are tried out already.
fn try_out(app: &Shared, row: &Value) {
    let (Ok(turn), Some(id)) = (app.mcp.checks.clone().try_acquire_owned(), row["id"].as_str()) else { return };
    let (app, id) = (app.clone(), id.to_owned());
    tokio::spawn(async move {
        if let Err(Failure::Internal(error)) = access::check(&app, &id).await {
            tracing::warn!("cannot try connector {id}: {error}");
        }
        drop(turn);
    });
}

static CHANGES: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("name", text().min(1).max(200).optional()),
        ("description", text().max(1000).optional()),
        ("serverUrl", url().optional()),
        ("authType", one_of(KINDS).optional()),
        ("status", one_of(&["active", "inactive"]).optional()),
        ("credentials", Schema::Record.optional()),
        // For programs, which nobody can change.
        ("serverEnv", Schema::Texts.optional()),
    ])
});

pub async fn update(State(app): State<Shared>, User(user): User, Path(path): One, body: Json) -> Answer {
    // Credentials are for one server.
    const QUERY: &str = "
        UPDATE mcp_connectors
        SET name = coalesce($2::text, name), description = coalesce($3::text, description),
          server_url = coalesce($4, server_url), auth_type = coalesce($5, auth_type),
          status = coalesce($6::text, status), error_message = NULL, updated_at = now(),
          credentials_encrypted = CASE WHEN $7::text IS NOT NULL THEN pgp_sym_encrypt($7, $8)
            WHEN NOT $9 THEN credentials_encrypted END
        WHERE id = $1";
    let body = body.validated(&CHANGES)?;
    let found = find_to_change(&app, &path, user).await?;
    if body.as_object().is_none_or(|body| body.keys().all(|name| name == "serverEnv")) {
        return data(found);
    }
    let text = |name: &str| body[name].as_str();
    if let Some(url) = text("serverUrl") {
        check_url(url)?;
    }
    let origin = |url: Option<&str>| url.and_then(|url| Url::parse(url).ok()).map(|url| url.origin());
    let elsewhere = text("serverUrl").is_some() && origin(text("serverUrl")) != origin(found["server_url"].as_str());
    let values = params![
        &path.1, text("name"), text("description"), text("serverUrl"), text("authType"), text("status"),
        body.get("credentials").map(Value::to_string), &app.vault.passphrase, elsewhere,
    ];
    app.db.all(QUERY, values).await?;
    changed(&app, &path.1).await;
    data(show(&app, &path.1).await?)
}

pub async fn remove(State(app): State<Shared>, User(user): User, Path(path): One) -> Answer {
    let found = find_to_change(&app, &path, user).await?;
    if found["transport_type"] == "stdio" && found["scope"] == "workspace" {
        return fail(403, "Cannot delete built-in connector");
    }
    app.db.all("DELETE FROM mcp_connectors WHERE id = $1", params![&path.1]).await?;
    changed(&app, &path.1).await;
    data(json!({ "id": path.1, "deleted": true }))
}

pub async fn test(State(app): State<Shared>, User(user): User, Path(path): One) -> Answer {
    find(&app, &path, user).await?;
    data(match access::check(&app, &path.1).await? {
        Ok(tools) => json!({ "success": true, "toolCount": tools.len(), "tools": access::summaries(&tools) }),
        Err(error) => json!({ "success": false, "toolCount": 0, "error": error.reason }),
    })
}

pub async fn tools(State(app): State<Shared>, User(user): User, Path(path): One) -> Answer {
    let row = find(&app, &path, user).await?;
    let status = row["status"].as_str().unwrap_or_default();
    if status != "active" {
        let known = row["capabilities_cache"]["tools"]["list"].as_array().cloned().unwrap_or_default();
        let count = known.len();
        let message = format!("Connector is {status}; returning {count} cached tool(s).");
        let mut shown = json!({ "data": known, "status": status, "message": message });
        if !row["error_message"].is_null() {
            shown["error"] = row["error_message"].clone();
        }
        return answer(if count > 0 { 200 } else { 503 }, shown);
    }
    let found = match access::open(&app, &path.1).await? {
        Ok(mut server) => server.tools().await,
        Err(error) => Err(error),
    };
    match found {
        Ok(tools) => data(tools),
        Err(error) => {
            answer(503, json!({ "data": [], "error": "Connector unreachable", "message": error.reason }))
        }
    }
}

static ADDRESS: LazyLock<Schema> = LazyLock::new(|| object([("url", url().max(4000))]));

pub async fn discover(
    State(app): State<Shared>,
    User(user): User,
    Path(workspace): Path<String>,
    body: Json,
) -> Answer {
    let body = body.validated(&ADDRESS)?;
    check_member(&app, &workspace, user).await?;
    data(mcp::discover::discover(&app.mcp, body["url"].as_str().unwrap_or_default()).await)
}

static AUTHORIZE: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("authorizationEndpoint", url().max(2000)),
        ("tokenEndpoint", url().max(2000)),
        ("mcpServerUrl", url().max(2000)),
        ("scopes", list_of(text().max(200)).max(200).optional()),
        ("clientId", text().max(1000).optional()),
        ("registrationEndpoint", url().max(2000).optional()),
        ("connectorId", uuid().optional()),
        ("connectorName", text().max(200).optional()),
    ])
});

pub async fn authorize(
    State(app): State<Shared>,
    User(user): User,
    Path(workspace): Path<String>,
    body: Json,
) -> Answer {
    let body = body.validated(&AUTHORIZE)?;
    let text = |name: &str| body[name].as_str().filter(|text| !text.is_empty()).map(str::to_owned);
    check_member(&app, &workspace, user).await?;
    let connector = text("connectorId");
    if let Some(id) = &connector {
        find_to_change(&app, &(workspace.clone(), id.clone()), user).await?;
    }
    let consent = Consent {
        user,
        workspace,
        connector,
        name: text("connectorName"),
        url: text("mcpServerUrl").unwrap_or_default(),
        token_url: text("tokenEndpoint").unwrap_or_default(),
        client: text("clientId"),
    };
    let at = Endpoints {
        authorize: body["authorizationEndpoint"].as_str().unwrap_or_default(),
        register: body["registrationEndpoint"].as_str(),
        scopes: body["scopes"].as_array().into_iter().flatten().filter_map(Value::as_str).collect(),
    };
    match consent.ask(&app, at).await? {
        Ok(url) => data(json!({ "authorizationUrl": url })),
        Err(error) => answer(502, json!({ "error": format!("Failed to build OAuth URL: {error}") })),
    }
}

/// A server sent someone back. The website goes on, as it knows who it is.
pub async fn returned(State(app): State<Shared>, Query(query): Given) -> Answer {
    let given = |name: &str| query.get(name).map(String::as_str);
    let known = match (given("error"), given("code"), given("state")) {
        (Some(error), ..) => vec![("error", given("error_description").unwrap_or(error))],
        (None, Some(code), Some(state)) => vec![("code", code), ("state", state)],
        _ => vec![("error", "Missing authorization code or state")],
    };
    let url = format!("{}/connect/server#{}", app.mail.site, encode(&known));
    Ok((StatusCode::FOUND, [(header::LOCATION, url)]).into_response())
}

static FINISH: LazyLock<Schema> =
    LazyLock::new(|| object([("code", text().min(1).max(4000)), ("state", text().min(1).max(12_000))]));

pub async fn finish(State(app): State<Shared>, User(user): User, body: Json) -> Answer {
    let body = body.validated(&FINISH)?;
    let text = |name: &str| body[name].as_str().unwrap_or_default();
    let Some((consent, nonce)) = Consent::open(&app, text("state"), user) else {
        return fail(400, "This is not valid any more. Please try connecting again.");
    };
    // They may have been removed in the meantime.
    let role = role(&app, &consent.workspace, user).await?;
    if let Some(id) = &consent.connector {
        find_to_change(&app, &(consent.workspace.clone(), id.clone()), user).await?;
    }
    let credentials = match consent.accept(&app, &nonce, text("code")).await {
        Ok(credentials) => credentials,
        Err(error) => return answer(400, json!({ "error": error.reason })),
    };
    let name = consent.name.as_deref().unwrap_or("MCP Server");
    let row = match &consent.connector {
        Some(id) => {
            access::keep(&app, id, &credentials).await?;
            changed(&app, id).await;
            show(&app, id).await?
        }
        None => {
            check_url(&consent.url)?;
            let new = New {
                workspace: &consent.workspace,
                user,
                // Only admins add them for everybody.
                scope: if is_admin(&role) { "workspace" } else { "user" },
                project: None,
                name,
                about: None,
                transport: "streamable_http",
                url: &consent.url,
                kind: "oauth2",
                credentials: Some(&credentials),
            };
            add(&app, &new).await?
        }
    };
    try_out(&app, &row);
    data(json!({ "connectorId": row["id"], "connectorName": row["name"] }))
}
