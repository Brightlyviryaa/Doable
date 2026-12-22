//! Connecting services such as Slack or Supabase, and what admins allow of them.
//!
//! Services send people back to `/integrations/…/callback`, which goes on to the
//! website: only there is known who somebody is. So nobody can connect, by a
//! link, a service to the account of someone else.

use std::{
    collections::{HashMap, HashSet},
    sync::{LazyLock, Mutex, PoisonError},
    time::Duration,
};

use axum::{
    extract::{Path, Query, RawQuery, State},
    http::{HeaderName, StatusCode, header},
    response::{
        IntoResponse,
        sse::{Event, KeepAlive, Sse},
    },
};
use chrono::Utc;
use futures_util::stream::unfold;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use uuid::Uuid;

use super::{edit_project, find_project, whole_number};
use crate::{
    Shared,
    audit::{Client, Target, record},
    db::{iso, json as jsonb},
    http::{Answer, Failure, Json, PlatformAdmin, User, answer, data, fail, refuse},
    integrations::{self as services, Access, CATEGORIES, Connection, Request, Way, all, find},
    limits::MAX_PROVISIONS,
    params,
    social::encode,
    supabase::{self, Refused},
    zod::{Bool, Schema, is_uuid, list, object, one_of, text, uuid},
};

type Given = Query<HashMap<String, String>>;
type One = Path<String>;

const SCOPES: &[&str] = &["workspace", "project", "user"];

fn id() -> Schema {
    text().min(1)
}

fn failed(status: StatusCode, message: String) -> Answer {
    answer(status.as_u16(), json!({ "error": message }))
}

/// How someone belongs to a workspace.
async fn role(app: &Shared, workspace: &str, user: Uuid) -> Result<String, Failure> {
    const QUERY: &str = "SELECT role::text AS role FROM workspace_members WHERE workspace_id = $1 AND user_id = $2";
    if is_uuid(workspace)
        && let Some(member) = app.db.one(QUERY, params![workspace, user]).await?
    {
        return Ok(member["role"].as_str().unwrap_or_default().to_owned());
    }
    fail(403, "Not a member of this workspace")
}

async fn admin(app: &Shared, workspace: &str, user: Uuid) -> Result<(), Failure> {
    match role(app, workspace, user).await?.as_str() {
        "owner" | "admin" => Ok(()),
        _ => fail(403, "Admin or owner role required"),
    }
}

/// Whether a user may connect a service there: for themselves, for a project that
/// they can change, or for a workspace that they manage.
async fn may_connect(app: &Shared, request: &Request) -> Result<(), Failure> {
    if request.scope == "workspace" {
        admin(app, &request.workspace, request.user).await?;
    } else {
        role(app, &request.workspace, request.user).await?;
    }
    if let Some(project) = &request.project {
        edit_project(app, project, request.user).await?;
        if find_project(app, project).await? != request.workspace {
            return fail(404, "Project not found");
        }
    }
    Ok(())
}

// The catalog, which anyone can read.

fn summary(one: &Value, connected: bool) -> Value {
    let mut shown = json!({ "connected": connected, "actionCount": one["actions"].as_array().map_or(0, Vec::len) });
    for name in ["id", "displayName", "description", "logoUrl", "category", "authType", "tier"] {
        shown[name] = one[name].clone();
    }
    if one["customAuthFields"].as_array().is_some_and(|fields| !fields.is_empty()) {
        shown["customAuthFields"] = one["customAuthFields"].clone();
    }
    if let Some(account) = one["enhancedAuth"].as_object() {
        let known = ["providerKey", "connectLabel", "requiresResourceSelection", "resourceLabel"];
        let known = known.into_iter().filter_map(|name| Some((name.to_owned(), account.get(name)?.clone())));
        shown["enhancedAuth"] = Value::Object(known.collect());
    }
    shown
}

/// Which services a workspace has, and which its admins and those of the platform
/// allow. If they chose none, all are.
async fn in_workspace(
    app: &Shared,
    workspace: &str,
    user: Uuid,
    everything: bool,
) -> Result<(HashSet<String>, Option<HashSet<String>>), Failure> {
    const QUERY: &str = "
        SELECT integration_id, false AS enabled FROM integration_connections
        WHERE workspace_id = $1 AND status = 'active' AND (user_id = $2 OR scope <> 'user')
        UNION SELECT integration_id, true FROM workspace_enabled_integrations WHERE workspace_id = $1 AND enabled
        UNION SELECT integration_id, true FROM platform_enabled_integrations WHERE enabled";
    let (mut connected, mut enabled) = (HashSet::new(), HashSet::new());
    for row in app.db.all(QUERY, params![workspace, user]).await? {
        let of = if row["enabled"] == true { &mut enabled } else { &mut connected };
        of.extend(row["integration_id"].as_str().map(str::to_owned));
    }
    Ok((connected, Some(enabled).filter(|enabled| !enabled.is_empty() && !everything)))
}

pub async fn catalog(State(app): State<Shared>, user: Result<User, Failure>, Query(query): Given) -> Answer {
    let given = |name: &str| query.get(name).filter(|text| !text.is_empty());
    let number = |name: &str| given(name).and_then(|text| whole_number(text)).filter(|number| *number > 0);
    let (limit, offset) = (number("limit").map_or(usize::MAX, |most| most.min(1000) as usize), number("offset"));
    let wanted = query.get("search").or(query.get("q")).map(|text| text.to_lowercase());
    // Others do not learn what a workspace uses.
    let member = match (given("workspaceId"), user) {
        (Some(workspace), Ok(User(user))) if role(&app, workspace, user).await.is_ok() => Some((workspace, user)),
        _ => None,
    };
    let (connected, enabled) = match member {
        Some((workspace, user)) => {
            in_workspace(&app, workspace, user, query.get("showAll").is_some_and(|all| all == "true")).await?
        }
        None => Default::default(),
    };
    let found: Vec<_> = all()
        .filter(|one| given("category").is_none_or(|category| one["category"] == **category))
        .filter(|one| given("authType").is_none_or(|kind| one["authType"] == **kind))
        .filter(|one| wanted.as_ref().is_none_or(|wanted| services::matches(one, wanted)))
        .filter(|one| enabled.as_ref().is_none_or(|on| one["id"].as_str().is_some_and(|id| on.contains(id))))
        .collect();
    let skipped = offset.map_or(0, |offset| offset as usize);
    let shown = found.iter().skip(skipped).take(limit);
    let shown = shown.map(|one| summary(one, one["id"].as_str().is_some_and(|id| connected.contains(id))));
    answer(200, json!({ "data": shown.collect::<Vec<_>>(), "categories": *CATEGORIES, "total": found.len() }))
}

pub async fn to_catalog(RawQuery(query): RawQuery) -> Answer {
    let query = query.filter(|query| !query.is_empty()).map(|query| format!("?{query}")).unwrap_or_default();
    Ok((StatusCode::FOUND, [(header::LOCATION, format!("/integrations/catalog{query}"))]).into_response())
}

pub async fn read(Path(id): One) -> Answer {
    match find(&id) {
        Some(one) => data(one.clone()),
        None => fail(404, "Integration not found"),
    }
}

// Connections.

pub async fn connections(State(app): State<Shared>, User(user): User, Query(query): Given) -> Answer {
    const QUERY: &str = "
        SELECT id, integration_id, display_name, scope, project_id, auth_type, status, error_message, created_at,
          updated_at
        FROM integration_connections WHERE workspace_id = $1 AND (user_id = $2 OR scope = 'workspace')
        ORDER BY integration_id, created_at DESC";
    let workspace = workspace(&query)?;
    role(&app, workspace, user).await?;
    let rows = app.db.all(QUERY, params![workspace, user]).await?;
    let show = |row: &Value| {
        let known = row["integration_id"].as_str().and_then(find);
        let name = [&row["display_name"], known.map_or(&Value::Null, |known| &known["displayName"])];
        let mut shown = json!({
            "id": row["id"], "integrationId": row["integration_id"],
            "displayName": name.into_iter().find(|name| !name.is_null()).unwrap_or(&row["integration_id"]),
            "scope": row["scope"], "projectId": row["project_id"], "authType": row["auth_type"],
            "status": row["status"], "errorMessage": row["error_message"], "createdAt": row["created_at"],
            "updatedAt": row["updated_at"],
        });
        if let Some(known) = known {
            shown["logoUrl"] = known["logoUrl"].clone();
        }
        shown
    };
    data(rows.iter().map(show).collect::<Vec<_>>())
}

fn workspace(query: &HashMap<String, String>) -> Result<&str, Failure> {
    match query.get("workspaceId").filter(|id| !id.is_empty()) {
        Some(id) if is_uuid(id) => Ok(id),
        Some(_) => fail(400, "workspaceId must be a valid UUID"),
        None => fail(400, "workspaceId query parameter is required"),
    }
}

static CONNECT: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("workspaceId", uuid()),
        ("integrationId", id()),
        ("scope", one_of(SCOPES)),
        ("credentials", Schema::Record.default(json!({}))),
        ("displayName", text().max(200).optional()),
        ("projectId", uuid().optional()),
    ])
});

pub async fn connect(State(app): State<Shared>, User(user): User, body: Json) -> Answer {
    let body = body.validated(&CONNECT)?;
    let text = |name: &str| body[name].as_str().unwrap_or_default().to_owned();
    let request = Request {
        user,
        workspace: text("workspaceId"),
        integration: text("integrationId"),
        scope: text("scope"),
        project: body["projectId"].as_str().map(str::to_owned),
    };
    may_connect(&app, &request).await?;
    let Some(one) = find(&request.integration) else { return fail(404, "Integration not found") };
    let kind = one["authType"].as_str().unwrap_or_default();
    if kind == "oauth2" && body["credentials"]["access_token"].as_str().is_none_or(str::is_empty) {
        return fail(400, "OAuth2 integrations must be connected via the OAuth flow");
    }
    let new = Connection {
        request: &request,
        integration: &request.integration,
        kind,
        credentials: &body["credentials"],
        name: body["displayName"].as_str(),
        more: json!({}),
        replace: false,
    };
    let saved = services::save(&app, &new).await?;
    if let Some(project) = &request.project {
        services::changed(&app, project, user).await;
    }
    let name = if saved["display_name"].is_null() { &one["displayName"] } else { &saved["display_name"] };
    let saved = json!({
        "id": saved["id"], "integrationId": saved["integration_id"], "displayName": name, "scope": saved["scope"],
        "status": saved["status"], "createdAt": saved["created_at"],
    });
    answer(201, json!({ "data": saved }))
}

pub async fn disconnect(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    const QUERY: &str = "SELECT user_id, workspace_id, project_id FROM integration_connections WHERE id = $1";
    let found = if is_uuid(&id) { app.db.one(QUERY, params![&id]).await? } else { None };
    let Some(found) = found else { return fail(404, "Connection not found") };
    if found["user_id"] != user.to_string() {
        admin(&app, found["workspace_id"].as_str().unwrap_or_default(), user).await?;
    }
    app.db.all("DELETE FROM integration_connections WHERE id = $1", params![&id]).await?;
    if let Some(project) = found["project_id"].as_str() {
        services::changed(&app, project, user).await;
    }
    data(json!({ "id": id, "deleted": true }))
}

// Giving access at the service itself.

fn asked(user: Uuid, id: String, workspace: &str, query: &HashMap<String, String>) -> Result<Request, Failure> {
    let scope = query.get("scope").map_or("user", String::as_str);
    if !SCOPES.contains(&scope) {
        return fail(400, "scope must be workspace, project or user");
    }
    let project = query.get("projectId").cloned();
    Ok(Request { user, workspace: workspace.to_owned(), integration: id, scope: scope.to_owned(), project })
}

pub async fn authorize(
    State(app): State<Shared>,
    User(user): User,
    Path(id): One,
    Query(query): Given,
) -> Answer {
    let request = asked(user, id, workspace(&query)?, &query)?;
    may_connect(&app, &request).await?;
    let Some(one) = find(&request.integration) else { return fail(404, "Integration not found") };
    if one["authType"] != "oauth2" {
        return fail(400, "This integration does not use OAuth2");
    }
    // Some of the list lack the address to sign in at.
    if Way::Direct.at(one).is_none() {
        return fail(400, "This integration cannot be connected yet");
    }
    match services::consent(&app, Way::Direct, one, &request).await? {
        Some(url) => answer(200, json!({ "authorizationUrl": url })),
        None => {
            let why = services::not_set_up(&app, Way::Direct, one, &request.integration);
            answer(500, json!({ "error": format!("Failed to build authorization URL: {why}") }))
        }
    }
}

pub async fn authorize_account(
    State(app): State<Shared>,
    User(user): User,
    Path(id): One,
    Query(query): Given,
) -> Answer {
    let Some(workspace) = query.get("workspaceId").filter(|id| !id.is_empty()) else {
        return fail(400, "workspaceId is required");
    };
    let request = asked(user, id, workspace, &query)?;
    may_connect(&app, &request).await?;
    let one = find(&request.integration);
    let Some((one, (key, _))) = one.and_then(|one| Some((one, Way::Account.at(one)?))) else {
        return fail(404, "Enhanced auth not available for this integration");
    };
    match services::consent(&app, Way::Account, one, &request).await? {
        Some(url) => answer(200, json!({ "authorizationUrl": url })),
        None => {
            let variable = key.to_uppercase().replace('-', "_");
            let error = format!(
                "Enhanced auth OAuth not configured for {}. Set OAUTH_{variable}_CLIENT_ID and _CLIENT_SECRET in \
                 .env, or register an OAuth app for \"{key}\" in admin settings.",
                one["displayName"].as_str().unwrap_or_default()
            );
            answer(500, json!({ "error": error }))
        }
    }
}

/// A service sent someone back. The website goes on, as it knows who it is.
pub async fn returned(State(app): State<Shared>, Query(query): Given) -> Answer {
    let given = |name: &str| query.get(name).map(String::as_str);
    let known = match (given("error"), given("code"), given("state")) {
        (Some(error), ..) => vec![("error", given("error_description").unwrap_or(error))],
        (None, Some(code), Some(state)) => vec![("code", code), ("state", state)],
        _ => vec![("error", "Missing code or state parameter")],
    };
    let url = format!("{}/connect/integration#{}", app.mail.site, encode(&known));
    Ok((StatusCode::FOUND, [(header::LOCATION, url)]).into_response())
}

static FINISH: LazyLock<Schema> =
    LazyLock::new(|| object([("code", id().max(4000)), ("state", id().max(4000))]));

/// The step in which something of an account is chosen.
const CHOOSE: &str = "choose";

pub async fn finish(State(app): State<Shared>, User(user): User, body: Json) -> Answer {
    let body = body.validated(&FINISH)?;
    let text = |name: &str| body[name].as_str().unwrap_or_default();
    let known = Request::open(&app, text("state"), user);
    let known = known.and_then(|(request, step, nonce)| Some((find(&request.integration)?, request, step, nonce)));
    let Some((one, request, step, nonce)) = known else {
        return fail(400, "This is not valid any more. Please try connecting again.");
    };
    // They may have been removed in the meantime.
    may_connect(&app, &request).await?;
    let (way, access) = match services::accept(&app, one, &request, (&step, &nonce), text("code")).await? {
        Ok(access) => access,
        Err(reason) => return answer(400, json!({ "error": reason })),
    };
    let name = one["displayName"].as_str().unwrap_or_default();
    let done = json!({ "integrationId": request.integration, "displayName": name });
    if way == Way::Direct {
        // The Node API renews access with what is saved here.
        let Access { tokens, keys: (client, secret) } = access;
        let mut credentials = json!({
            "access_token": tokens["access_token"], "claimed_at": Utc::now().timestamp(),
            "token_url": one["oauth2Config"]["tokenUrl"], "client_id": client, "client_secret": secret,
        });
        for name in ["refresh_token", "expires_in"] {
            if !tokens[name].is_null() {
                credentials[name] = tokens[name].clone();
            }
        }
        credentials["data"] = tokens;
        let new = Connection {
            request: &request,
            integration: &request.integration,
            kind: "oauth2",
            credentials: &credentials,
            name: Some(&format!("{name} connection")),
            more: json!({ "connected_at": iso(Utc::now()) }),
            replace: true,
        };
        services::save(&app, &new).await?;
        if let Some(project) = &request.project {
            services::changed(&app, project, user).await;
        }
        return data(done);
    }
    let (key, _) = way.at(one).ok_or("no account")?;
    let new = Connection {
        // Only the user goes to their account.
        request: &Request { scope: "user".into(), project: None, ..request.clone() },
        integration: key,
        kind: "oauth2",
        credentials: &supabase::as_saved(&access.tokens, None),
        name: Some(&format!("{name} Management API")),
        more: json!({ "via": "enhanced_auth_sibling" }),
        replace: true,
    };
    services::save(&app, &new).await?;
    let token = access.tokens["access_token"].as_str().unwrap_or_default();
    let found = match supabase::projects(&app, token).await {
        Ok(found) => found,
        Err(refused) => return answer(400, json!({ "error": refused.reason })),
    };
    // Without any, a new one can still be made with the account.
    if found.is_empty() {
        return data(done);
    }
    let (session, _) = request.sign(&app, CHOOSE)?;
    let label = &one["enhancedAuth"]["resourceLabel"];
    let show = |one: &Value| json!({ "id": one["id"], "name": one["name"], "description": one["description"] });
    let resources: Vec<_> = found.iter().map(show).collect();
    data(json!({
        "integrationId": request.integration, "displayName": name, "logoUrl": one["logoUrl"], "label": label,
        "session": session, "resources": resources,
    }))
}

static CHOICE: LazyLock<Schema> =
    LazyLock::new(|| object([("session", id().max(4000)), ("resourceId", id().max(200))]));

/// Connects what was chosen of an account.
pub async fn choose(State(app): State<Shared>, User(user): User, body: Json) -> Answer {
    let body = body.validated(&CHOICE)?;
    let text = |name: &str| body[name].as_str().unwrap_or_default();
    let known = Request::open(&app, text("session"), user).filter(|(_, step, _)| step == CHOOSE);
    let Some((request, ..)) = known else {
        return fail(400, "Session expired. Please try connecting again.");
    };
    may_connect(&app, &request).await?;
    let Some(token) = supabase::token(&app, user, &request.workspace).await? else {
        return fail(400, "Session expired. Please try connecting again.");
    };
    match adopt(&app, &token, &request, text("resourceId"), "enhanced_auth").await? {
        Ok((_, name)) => data(json!({ "integrationId": request.integration, "displayName": name })),
        Err((_, reason)) => answer(400, json!({ "error": reason })),
    }
}

/// Connects a project of Supabase, and returns the id and the name of the
/// connection, or a status and why not.
async fn adopt(
    app: &Shared,
    token: &str,
    request: &Request,
    reference: &str,
    via: &str,
) -> Result<Result<(Value, String), (u16, String)>, Failure> {
    let found = async {
        let projects = supabase::projects(app, token).await.map_err(why)?;
        let Some(project) = projects.into_iter().find(|project| project["id"] == reference) else {
            let gone = "Supabase project not found — it may have been deleted or is not accessible with your token";
            return Err((404, gone.to_owned()));
        };
        let credentials = supabase::credentials(app, token, reference).await.map_err(why)?;
        supabase::check(app, &credentials).await.map_err(why)?;
        Ok((project, credentials))
    };
    let (project, credentials) = match found.await {
        Ok(found) => found,
        Err(why) => return Ok(Err(why)),
    };
    let has = |name: &str| credentials[name].is_string();
    let keys = match (has("serviceRoleKey"), has("anonKey")) {
        (true, true) => "service_role+anon",
        (true, false) => "service_role",
        _ => "anon",
    };
    let name = format!("Supabase: {}", project["name"].as_str().unwrap_or(reference));
    let name: String = name.chars().take(200).collect();
    let new = Connection {
        request,
        integration: "supabase",
        kind: "custom_auth",
        credentials: &credentials,
        name: Some(&name),
        more: json!({
            "projectRef": reference, "region": project["meta"]["region"], "keyType": keys, "connectedVia": via,
        }),
        replace: true,
    };
    let saved = services::save(app, &new).await?;
    if let Some(project) = &request.project {
        services::changed(app, project, request.user).await;
    }
    Ok(Ok((saved["id"].clone(), name)))
}

/// Why Supabase does not do something, and the status that says it.
fn why(refused: Refused) -> (u16, String) {
    if refused.signed_out { (412, SIGN_IN.into()) } else { (502, refused.reason) }
}

// Projects at Supabase.

/// The website then asks for access to the account.
const SIGN_IN: &str = "supabase_oauth_required";

async fn account(app: &Shared, user: Uuid, workspace: &str) -> Result<String, Failure> {
    match supabase::token(app, user, workspace).await? {
        Some(token) => Ok(token),
        None => fail(412, SIGN_IN),
    }
}

async fn of_account(app: &Shared, user: Uuid, query: &HashMap<String, String>) -> Result<String, Failure> {
    let workspace = workspace(query)?;
    role(app, workspace, user).await?;
    account(app, user, workspace).await
}

fn found(found: Result<Vec<Value>, Refused>) -> Answer {
    match found.map_err(why) {
        Ok(found) => data(found),
        Err((status, error)) => answer(status, json!({ "error": error })),
    }
}

pub async fn organizations(State(app): State<Shared>, User(user): User, Query(query): Given) -> Answer {
    let token = of_account(&app, user, &query).await?;
    found(supabase::organizations(&app, &token).await)
}

pub async fn supabase_projects(State(app): State<Shared>, User(user): User, Query(query): Given) -> Answer {
    let token = of_account(&app, user, &query).await?;
    found(supabase::projects(&app, &token).await)
}

/// To connect Supabase to a project that a user can change.
async fn for_project(app: &Shared, user: Uuid, project: &str) -> Result<Request, Failure> {
    let request = Request {
        user,
        workspace: find_project(app, project).await?,
        integration: "supabase".into(),
        scope: "project".into(),
        project: Some(project.to_owned()),
    };
    may_connect(app, &request).await?;
    Ok(request)
}

static EXISTING: LazyLock<Schema> = LazyLock::new(|| object([("projectRef", id()), ("projectId", uuid())]));

pub async fn use_existing(State(app): State<Shared>, User(user): User, body: Json) -> Answer {
    let body = body.validated(&EXISTING)?;
    let text = |name: &str| body[name].as_str().unwrap_or_default();
    let request = for_project(&app, user, text("projectId")).await?;
    let token = account(&app, user, &request.workspace).await?;
    match adopt(&app, &token, &request, text("projectRef"), "use_existing").await? {
        Ok((id, name)) => {
            data(json!({ "connectionId": id, "projectRef": body["projectRef"], "displayName": name }))
        }
        Err((status, error)) => answer(status, json!({ "error": error })),
    }
}

static PROVISION: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("projectId", uuid()),
        ("orgId", id().max(200)),
        ("region", id().max(100)),
        ("name", text().max(100).optional()),
    ])
});

/// Who is making a project at Supabase now.
static PROVISIONING: LazyLock<Mutex<HashSet<Uuid>>> = LazyLock::new(Mutex::default);

struct Provisioning(Uuid);

impl Provisioning {
    fn start(user: Uuid) -> Option<Self> {
        let mut busy = PROVISIONING.lock().unwrap_or_else(PoisonError::into_inner);
        (busy.len() < MAX_PROVISIONS && busy.insert(user)).then_some(Self(user))
    }
}

impl Drop for Provisioning {
    fn drop(&mut self) {
        PROVISIONING.lock().unwrap_or_else(PoisonError::into_inner).remove(&self.0);
    }
}

/// Makes a project, telling what happens. It goes on when nobody listens any
/// more: what was made has to be connected.
pub async fn provision(State(app): State<Shared>, User(user): User, body: Json) -> Answer {
    let body = body.validated(&PROVISION)?;
    let text = |name: &str| body[name].as_str().unwrap_or_default().to_owned();
    let request = for_project(&app, user, &text("projectId")).await?;
    let token = account(&app, user, &request.workspace).await?;
    let Some(busy) = Provisioning::start(user) else {
        let error = "A Supabase project is already being provisioned for your account. Please wait for it to complete.";
        return fail(429, error);
    };
    let mut name = text("name").trim().to_owned();
    if name.is_empty() {
        let project = app.db.one("SELECT name FROM projects WHERE id = $1", params![text("projectId")]).await?;
        name = project.and_then(|row| row["name"].as_str().map(str::to_owned)).unwrap_or("Doable project".into());
    }
    let (owner, region) = (text("orgId"), text("region"));
    let (send, receive) = mpsc::channel::<Value>(8);
    tokio::spawn(async move {
        let _busy = busy;
        let made = make(&app, &request, &token, &name, (&owner, &region), &send).await;
        let last = match made {
            Ok(()) => json!({ "phase": "done", "message": format!("Supabase project \"{name}\" is ready.") }),
            Err(reason) => json!({ "phase": "error", "message": reason }),
        };
        let _ = send.send(last).await;
    });
    let steps = unfold(Some(receive), |receive| async {
        let mut receive = receive?;
        Some(match receive.recv().await {
            Some(step) => {
                let step = json!({ "type": "provision_progress", "data": step });
                (Ok::<_, std::convert::Infallible>(Event::default().data(step.to_string())), Some(receive))
            }
            None => (Ok(Event::default().data("[DONE]")), None),
        })
    });
    let steps = Sse::new(steps).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)));
    Ok(([(HeaderName::from_static("x-accel-buffering"), "no")], steps).into_response())
}

async fn make(
    app: &Shared,
    request: &Request,
    token: &str,
    name: &str,
    (owner, region): (&str, &str),
    send: &mpsc::Sender<Value>,
) -> Result<(), String> {
    let say = async |phase: &str, message: String| {
        let _ = send.send(json!({ "phase": phase, "message": message })).await;
    };
    let reason = |refused: Refused| refused.reason;
    say("creating", format!("Creating Supabase project \"{name}\"...")).await;
    let (reference, password) = supabase::create(app, token, name, owner, region).await.map_err(reason)?;
    say("waiting", "Waiting for project to become healthy (this can take up to 2 minutes)...".into()).await;
    supabase::wait(app, token, &reference).await.map_err(reason)?;
    say("fetching_keys", "Fetching project API keys...".into()).await;
    let mut credentials = supabase::credentials(app, token, &reference).await.map_err(reason)?;
    credentials["dbPassword"] = password.into();
    say("storing", "Storing credentials securely...".into()).await;
    let title: String = format!("Supabase: {name}").chars().take(200).collect();
    let new = Connection {
        request,
        integration: "supabase",
        kind: "custom_auth",
        credentials: &credentials,
        name: Some(&title),
        more: json!({
            "projectRef": reference, "region": region, "orgId": owner, "connectedVia": "provisioner",
            "provisionedAt": iso(Utc::now()),
        }),
        replace: true,
    };
    if let Err(failure) = services::save(app, &new).await {
        if let Failure::Internal(error) = failure {
            tracing::error!("cannot save access to the new project {reference}: {error}");
        }
        return Err(format!("The project {reference} was made, but could not be connected. Connect it as an existing one."));
    }
    if let Some(project) = &request.project {
        services::changed(app, project, request.user).await;
    }
    Ok(())
}

// What admins allow, and the keys of the platform at services.

fn about(id: &str) -> Target<'_> {
    Target::Of(Some(("integration", id)), None, None, None)
}

pub async fn list_apps(State(app): State<Shared>, User(user): User, Query(query): Given) -> Answer {
    const QUERY: &str = "
        SELECT id, integration_id AS \"integrationId\", client_id AS \"clientId\", workspace_id AS \"workspaceId\",
          is_global AS \"isGlobal\", extra_config AS \"extraConfig\", created_at AS \"createdAt\",
          updated_at AS \"updatedAt\"
        FROM oauth_apps WHERE $1::uuid IS NULL OR workspace_id = $1::uuid OR is_global ORDER BY integration_id, created_at";
    let workspace = query.get("workspaceId").filter(|id| !id.is_empty());
    match workspace {
        Some(workspace) => admin(&app, workspace, user).await?,
        // Those of all workspaces.
        None => platform_admin(&app, user, "Platform admin access required").await?,
    }
    data(app.db.all(QUERY, params![workspace.cloned()]).await?)
}

async fn platform_admin(app: &Shared, user: Uuid, otherwise: &str) -> Result<(), Failure> {
    match app.db.one("SELECT id FROM users WHERE id = $1 AND is_platform_admin", params![user]).await? {
        Some(_) => Ok(()),
        None => fail(403, otherwise),
    }
}

static APP: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("workspaceId", uuid().optional()),
        ("integrationId", id()),
        ("clientId", id().max(500)),
        ("clientSecret", id()),
        ("extraConfig", Schema::Record.optional()),
        ("isGlobal", Bool.optional()),
    ])
});

pub async fn save_app(State(app): State<Shared>, User(user): User, client: Client, body: Json) -> Answer {
    // The new keys take the place of the old ones.
    const QUERY: &str = "
        WITH old AS (
          DELETE FROM oauth_apps WHERE integration_id = $2 AND workspace_id IS NOT DISTINCT FROM $1::uuid)
        INSERT INTO oauth_apps (workspace_id, integration_id, client_id, client_secret_encrypted, credentials_format,
          extra_config, is_global)
        VALUES ($1::uuid, $2::text, $3,
          CASE WHEN $5 = 'envelope_v1' THEN decode($4, 'base64') ELSE pgp_sym_encrypt($4, $6) END, $5::text, $7,
          $1::uuid IS NULL)
        RETURNING id, integration_id AS \"integrationId\", client_id AS \"clientId\", workspace_id AS \"workspaceId\",
          is_global AS \"isGlobal\", created_at AS \"createdAt\"";
    let body = body.validated(&APP)?;
    let text = |name: &str| body[name].as_str().unwrap_or_default();
    let workspace = body["workspaceId"].as_str();
    // Those of a workspace are never for everyone.
    match workspace {
        Some(workspace) => admin(&app, workspace, user).await?,
        None if body["isGlobal"] == true => {
            platform_admin(&app, user, "Platform admin access required for global apps").await?;
        }
        None => return fail(400, "workspaceId or isGlobal is required"),
    }
    let id = text("integrationId");
    let Some(one) = find(id) else { return fail(404, "Integration not found") };
    if one["authType"] != "oauth2" {
        return fail(400, "This integration does not use OAuth2");
    }
    let (format, secret) = match workspace.filter(|_| app.vault.envelope) {
        Some(workspace) => ("envelope_v1", app.vault.encrypt(&app.db, workspace, text("clientSecret")).await?),
        None => ("pgp_sym", text("clientSecret").to_owned()),
    };
    let more = if body["extraConfig"].is_null() { json!({}) } else { body["extraConfig"].clone() };
    let values = params![workspace, id, text("clientId"), secret, format, &app.vault.passphrase, jsonb(&more)];
    let saved = app.db.one(QUERY, values).await?;
    let tail = text("clientId").chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect::<String>();
    let details = json!({ "isGlobal": workspace.is_none(), "workspaceId": workspace, "clientIdTail": tail });
    record(&app, user, &client, "integrations.oauth_app.upsert", about(id), &details).await;
    answer(201, json!({ "data": saved }))
}

pub async fn remove_app(State(app): State<Shared>, User(user): User, client: Client, Path(id): One) -> Answer {
    const QUERY: &str = "SELECT integration_id, workspace_id, is_global FROM oauth_apps WHERE id = $1";
    let found = if is_uuid(&id) { app.db.one(QUERY, params![&id]).await? } else { None };
    let Some(found) = found else { return fail(404, "OAuth app not found") };
    match found["workspace_id"].as_str() {
        Some(workspace) => admin(&app, workspace, user).await?,
        None => platform_admin(&app, user, "Platform admin access required to delete global OAuth apps").await?,
    }
    app.db.all("DELETE FROM oauth_apps WHERE id = $1", params![&id]).await?;
    let details =
        json!({ "oauthAppId": id, "isGlobal": found["is_global"], "workspaceId": found["workspace_id"] });
    let integration = found["integration_id"].as_str().unwrap_or(&id);
    record(&app, user, &client, "integrations.oauth_app.delete", about(integration), &details).await;
    data(json!({ "id": id, "deleted": true }))
}

fn managed(query: &HashMap<String, String>) -> Result<&str, Failure> {
    match query.get("workspaceId").filter(|id| !id.is_empty()) {
        Some(id) => Ok(id),
        None => fail(400, "workspaceId is required"),
    }
}

pub async fn list_enabled(State(app): State<Shared>, User(user): User, Query(query): Given) -> Answer {
    const QUERY: &str = "
        SELECT e.*, a.id AS oauth_app_id, a.client_id AS oauth_client_id
        FROM workspace_enabled_integrations e LEFT JOIN LATERAL (
          SELECT id, client_id FROM oauth_apps
          WHERE workspace_id = e.workspace_id AND integration_id = e.integration_id
          ORDER BY created_at DESC LIMIT 1) a ON true
        WHERE e.workspace_id = $1 ORDER BY e.integration_id";
    let workspace = managed(&query)?;
    admin(&app, workspace, user).await?;
    data(app.db.all(QUERY, params![workspace]).await?)
}

/// Allows a service, or not, in a workspace or on the platform. The second
/// question tells whether it has what it needs.
async fn enable(app: &Shared, workspace: Option<&str>, user: Uuid, one: &Value, on: bool) -> Result<Value, Failure> {
    const HERE: &str = "
        INSERT INTO workspace_enabled_integrations (workspace_id, integration_id, enabled, enabled_by, configured)
        VALUES ($1, $2::text, $3, $4, NOT $5::bool OR EXISTS (
          SELECT 1 FROM oauth_apps WHERE (workspace_id = $1 OR is_global) AND integration_id = $2))
        ON CONFLICT (workspace_id, integration_id) DO UPDATE SET enabled = EXCLUDED.enabled,
          configured = EXCLUDED.configured, enabled_by = EXCLUDED.enabled_by, updated_at = now()
        RETURNING *";
    const EVERYWHERE: &str = "
        INSERT INTO platform_enabled_integrations (integration_id, enabled, enabled_by, configured)
        VALUES ($1::text, $2, $3, CASE
          WHEN $4::bool THEN EXISTS (SELECT 1 FROM oauth_apps WHERE is_global AND integration_id = $1)
          WHEN $5::bool THEN EXISTS (SELECT 1 FROM platform_integration_credentials WHERE integration_id = $1)
          ELSE true END)
        ON CONFLICT (integration_id) DO UPDATE SET enabled = EXCLUDED.enabled,
          configured = EXCLUDED.configured, enabled_by = EXCLUDED.enabled_by, updated_at = now()
        RETURNING *";
    let (id, kind) = (one["id"].as_str(), one["authType"].as_str());
    let app_needed = kind == Some("oauth2") && one["requiresOAuthApp"] == true;
    let row = match workspace {
        Some(workspace) => app.db.one(HERE, params![workspace, id, on, user, app_needed]).await?,
        None => {
            let secret = matches!(kind, Some("secret_text" | "basic_auth" | "custom_auth"));
            app.db.one(EVERYWHERE, params![id, on, user, app_needed, secret]).await?
        }
    };
    Ok(row.unwrap_or_default())
}

static ENABLE: LazyLock<Schema> =
    LazyLock::new(|| object([("workspaceId", uuid()), ("integrationId", id()), ("enabled", Bool.default(true))]));

const NOT_LISTED: &str = "Integration not found in registry";

pub async fn enable_one(State(app): State<Shared>, User(user): User, body: Json) -> Answer {
    let body = body.validated(&ENABLE)?;
    let workspace = body["workspaceId"].as_str().unwrap_or_default();
    admin(&app, workspace, user).await?;
    let Some(one) = body["integrationId"].as_str().and_then(find) else { return fail(404, NOT_LISTED) };
    let row = enable(&app, Some(workspace), user, one, body["enabled"] == true).await?;
    answer(201, json!({ "data": row }))
}

async fn enable_all(app: &Shared, workspace: Option<&str>, user: Uuid, body: &Value) -> Answer {
    let mut rows = Vec::new();
    for one in body["integrationIds"].as_array().into_iter().flatten().filter_map(|id| find(id.as_str()?)) {
        rows.push(enable(app, workspace, user, one, body["enabled"] == true).await?);
    }
    answer(201, json!({ "data": rows }))
}

fn several() -> Schema {
    list(id()).min(1).max(50)
}

static ENABLE_ALL: LazyLock<Schema> = LazyLock::new(|| {
    object([("workspaceId", uuid()), ("integrationIds", several()), ("enabled", Bool.default(true))])
});

pub async fn enable_many(State(app): State<Shared>, User(user): User, body: Json) -> Answer {
    let body = body.validated(&ENABLE_ALL)?;
    let workspace = body["workspaceId"].as_str().unwrap_or_default();
    admin(&app, workspace, user).await?;
    enable_all(&app, Some(workspace), user, &body).await
}

pub async fn disable(State(app): State<Shared>, User(user): User, Path(id): One, Query(query): Given) -> Answer {
    const QUERY: &str = "DELETE FROM workspace_enabled_integrations WHERE workspace_id = $1 AND integration_id = $2";
    let workspace = managed(&query)?;
    admin(&app, workspace, user).await?;
    app.db.all(QUERY, params![workspace, &id]).await?;
    data(json!({ "integrationId": id, "disabled": true }))
}

pub async fn list_platform(State(app): State<Shared>, _: PlatformAdmin) -> Answer {
    const QUERY: &str = "
        SELECT e.*, a.id AS oauth_app_id, a.client_id AS oauth_client_id
        FROM platform_enabled_integrations e LEFT JOIN LATERAL (
          SELECT id, client_id FROM oauth_apps WHERE is_global AND integration_id = e.integration_id
          ORDER BY created_at DESC LIMIT 1) a ON true
        ORDER BY e.integration_id";
    let mut known = services::in_environment(&app);
    let mut rows = app.db.all(QUERY, params![]).await?;
    for row in &mut rows {
        let source = row["integration_id"].as_str().and_then(|id| known.remove(id)).map(|(source, _)| source);
        row["env_configured"] = source.is_some().into();
        row["env_source"] = source.into();
    }
    // Those that only the environment has, in the order of the list.
    let only = all().filter_map(|one| {
        let (source, client) = known.remove(one["id"].as_str()?)?;
        Some(json!({
            "integration_id": one["id"], "enabled": false, "configured": true, "env_configured": true,
            "env_source": source, "oauth_app_id": null, "oauth_client_id": client, "enabled_by": null,
            "notes": null, "created_at": null, "updated_at": null,
        }))
    });
    let only: Vec<_> = only.collect();
    answer(200, json!({ "data": rows, "envConfigured": only }))
}

static ENABLE_PLATFORM: LazyLock<Schema> =
    LazyLock::new(|| object([("integrationId", id()), ("enabled", Bool.default(true))]));

pub async fn enable_platform(State(app): State<Shared>, PlatformAdmin(user): PlatformAdmin, body: Json) -> Answer {
    let body = body.validated(&ENABLE_PLATFORM)?;
    let Some(one) = body["integrationId"].as_str().and_then(find) else { return fail(404, NOT_LISTED) };
    let row = enable(&app, None, user, one, body["enabled"] == true).await?;
    answer(201, json!({ "data": row }))
}

static ENABLE_PLATFORM_ALL: LazyLock<Schema> =
    LazyLock::new(|| object([("integrationIds", several()), ("enabled", Bool.default(true))]));

pub async fn enable_platform_many(
    State(app): State<Shared>,
    PlatformAdmin(user): PlatformAdmin,
    body: Json,
) -> Answer {
    enable_all(&app, None, user, &body.validated(&ENABLE_PLATFORM_ALL)?).await
}

pub async fn disable_platform(State(app): State<Shared>, _: PlatformAdmin, Path(id): One) -> Answer {
    app.db.all("DELETE FROM platform_enabled_integrations WHERE integration_id = $1", params![&id]).await?;
    data(json!({ "integrationId": id, "disabled": true }))
}

pub async fn in_environment(State(app): State<Shared>, _: PlatformAdmin) -> Answer {
    let mut known = services::in_environment(&app);
    let shown = all().filter_map(|one| {
        let (source, client) = known.remove(one["id"].as_str()?)?;
        let name = &one["displayName"];
        Some(json!({ "integrationId": one["id"], "source": source, "clientId": client, "displayName": name }))
    });
    data(shown.collect::<Vec<_>>())
}

pub async fn list_credentials(State(app): State<Shared>, _: PlatformAdmin) -> Answer {
    const QUERY: &str = "
        SELECT integration_id AS \"integrationId\", auth_type AS \"authType\", display_hint AS \"displayHint\",
          updated_at AS \"updatedAt\"
        FROM platform_integration_credentials ORDER BY integration_id";
    data(app.db.all(QUERY, params![]).await?)
}

static CREDENTIALS: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("integrationId", id()),
        ("authType", one_of(&["secret_text", "basic_auth", "custom_auth"])),
        ("credentials", Schema::Record),
        ("displayHint", text().optional()),
    ])
});

pub async fn save_credentials(
    State(app): State<Shared>,
    PlatformAdmin(user): PlatformAdmin,
    client: Client,
    body: Json,
) -> Answer {
    const QUERY: &str = "
        INSERT INTO platform_integration_credentials AS known (integration_id, auth_type, credentials_encrypted,
          credentials_format, display_hint, created_by)
        VALUES ($1, $2, pgp_sym_encrypt($3, $4), 'pgp_sym', $5, $6)
        ON CONFLICT (integration_id) DO UPDATE SET auth_type = EXCLUDED.auth_type,
          credentials_encrypted = EXCLUDED.credentials_encrypted, credentials_format = EXCLUDED.credentials_format,
          display_hint = EXCLUDED.display_hint, updated_at = now()
        RETURNING id, integration_id AS \"integrationId\", auth_type AS \"authType\", updated_at AS \"updatedAt\"";
    let body = body.validated(&CREDENTIALS)?;
    let (id, kind) = (body["integrationId"].as_str().unwrap_or_default(), body["authType"].as_str());
    let Some(one) = find(id) else { return fail(404, NOT_LISTED) };
    if one["authType"].as_str() != kind {
        let (wanted, given) = (one["authType"].as_str().unwrap_or_default(), kind.unwrap_or_default());
        return failed(
            StatusCode::BAD_REQUEST,
            format!("Integration declares authType '{wanted}', got '{given}'"),
        );
    }
    let secret = body["credentials"].to_string();
    let values = params![id, kind, secret, &app.vault.passphrase, body["displayHint"].as_str(), user];
    let saved = app.db.one(QUERY, values).await?;
    let details = json!({ "authType": kind });
    record(&app, user, &client, "integrations.platform_credentials.upsert", about(id), &details).await;
    answer(201, json!({ "data": saved }))
}

pub async fn remove_credentials(
    State(app): State<Shared>,
    PlatformAdmin(user): PlatformAdmin,
    client: Client,
    Path(id): One,
) -> Answer {
    const QUERY: &str = "DELETE FROM platform_integration_credentials WHERE integration_id = $1 RETURNING id";
    if app.db.one(QUERY, params![&id]).await?.is_none() {
        return fail(404, "No credentials found for this integration");
    }
    record(&app, user, &client, "integrations.platform_credentials.delete", about(&id), &json!({})).await;
    data(json!({ "integrationId": id, "deleted": true }))
}

static TEST: LazyLock<Schema> = LazyLock::new(|| object([("integrationId", id())]));

/// Whether there are keys, and the service answers. The keys are not tried.
pub async fn test(State(app): State<Shared>, _: PlatformAdmin, body: Json) -> Answer {
    const APP: &str = "SELECT id FROM oauth_apps WHERE integration_id = $1 AND is_global LIMIT 1";
    const SECRET: &str = "SELECT auth_type FROM platform_integration_credentials WHERE integration_id = $1";
    let body = body.validated(&TEST)?;
    let id = body["integrationId"].as_str().unwrap_or_default();
    let Some(one) = find(id) else { return refuse(404, json!({ "ok": false, "error": NOT_LISTED })) };
    let login = &one["oauth2Config"];
    let result = match one["authType"].as_str().unwrap_or_default() {
        "oauth2" => {
            let url = login["authUrl"].as_str().unwrap_or_default();
            let known = app.integrations.from_environment(id, url).is_some()
                || app.db.one(APP, params![id]).await?.is_some();
            if !known {
                return answer(200, json!({ "ok": false, "error": "No OAuth credentials configured" }));
            }
            match services::reach(&app, login["tokenUrl"].as_str().unwrap_or_default()).await {
                Ok(status) => {
                    let message = format!("tokenUrl reachable (HTTP {})", status.as_u16());
                    json!({ "ok": !status.is_server_error(), "message": message })
                }
                Err(error) => json!({ "ok": false, "error": format!("tokenUrl unreachable: {error}") }),
            }
        }
        "none" => json!({ "ok": true, "message": "Nothing to test" }),
        _ => match app.db.one(SECRET, params![id]).await? {
            Some(row) => {
                let kind = row["auth_type"].as_str().unwrap_or_default();
                json!({ "ok": true, "message": format!("Configured ({kind})") })
            }
            None => json!({ "ok": false, "error": "No credentials configured" }),
        },
    };
    answer(200, result)
}

/// What a service can do. Its own code says so, which Node runs.
pub async fn actions(State(app): State<Shared>, Path(id): One) -> Answer {
    if find(&id).is_none() {
        return fail(404, "Integration not found");
    }
    let asked = json!({ "integration": id, "full": true });
    match app.gateway.ask("/internal/actions", &app.internal_secret, &asked).await {
        Ok(actions) => data(actions),
        Err(why) => fail(500, &format!("Failed to load actions: {why}")),
    }
}

/// Whether what someone connected works, and what to say about it. An error is
/// why it could not be tried.
async fn attempt(app: &Shared, id: &str, kind: &str, access: &Value) -> Result<(bool, String), String> {
    let text = |name: &str| access[name].as_str().filter(|text| !text.is_empty());
    let get = |url: &str| app.integrations.client.get(app.integrations.address(url));
    let bad = |why: &str| Ok((false, why.to_owned()));
    let mut result = (true, "Connection is active".to_owned());
    match (kind, id) {
        ("oauth2", _) => {
            let Some(token) = text("access_token") else { return bad("No access token found. Try reconnecting.") };
            if id == "gmail" {
                let request = get("https://www.googleapis.com/gmail/v1/users/me/profile").bearer_auth(token);
                let (status, profile) = services::ask(request).await?;
                result = match status.as_u16() {
                    200..=299 => (true, format!("Connected as {}", profile["emailAddress"].as_str().unwrap_or("unknown"))),
                    401 => (false, "Access token expired. Try reconnecting.".into()),
                    status => (false, format!("Gmail API returned {status}")),
                };
            }
        }
        ("custom_auth", "supabase") => {
            let (Some(url), Some(key)) = (text("url"), text("apiKey")) else {
                return bad("Missing project URL or API key.");
            };
            // Its address is what someone wrote: it must not lead into this network.
            let request = app.mcp.request(reqwest::Method::GET, &app.integrations.address(&format!("{url}/rest/v1/")));
            let request = request.map_err(|error| error.reason).map(|request| request.header("apikey", key).bearer_auth(key));
            let answer = match request {
                Ok(request) => services::ask(request).await,
                Err(why) => Err(why),
            };
            result = match answer {
                Err(why) => (false, format!("Cannot reach Supabase: {why}")),
                Ok((status, _)) if status.is_success() => {
                    (true, format!("Connected to {}", url.replacen("https://", "", 1).replacen(".supabase.co", "", 1)))
                }
                Ok((status, _)) => {
                    let reason = status.canonical_reason().unwrap_or_default();
                    (false, format!("Supabase API returned {}: {reason}", status.as_u16()))
                }
            };
        }
        ("secret_text", "google_gemini") => {
            let Some(key) = ["apiKey", "auth", "token"].into_iter().find_map(text) else { return bad("Missing API key.") };
            let request = get("https://generativelanguage.googleapis.com/v1beta/models").header("x-goog-api-key", key);
            result = match services::ask(request).await {
                Err(why) => (false, format!("Cannot reach Gemini API: {why}")),
                Ok((status, _)) if status.is_success() => (true, "Gemini API key is valid".into()),
                Ok((status, body)) if [400, 401, 403].contains(&status.as_u16()) => {
                    let why = body["error"]["message"].as_str().unwrap_or_default();
                    let why: String = why.chars().take(200).collect();
                    let start = format!("Invalid or unauthorized Gemini API key (HTTP {})", status.as_u16());
                    (false, if why.is_empty() { start } else { format!("{start}: {why}") })
                }
                Ok((status, _)) => (false, format!("Gemini API returned HTTP {}", status.as_u16())),
            };
        }
        _ => {}
    }
    // The code of the service may know a way to try it, but it does not have to.
    let asked = json!({ "integration": id, "credentials": access });
    if let Ok(checked) = app.gateway.ask("/internal/validate", &app.internal_secret, &asked).await
        && checked["valid"] == false
    {
        result = (false, checked["error"].as_str().unwrap_or("Validation failed").to_owned());
    }
    Ok(result)
}

pub async fn test_connection(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    const QUERY: &str = "
        SELECT user_id, workspace_id, integration_id, scope::text AS scope FROM integration_connections WHERE id = $1";
    const ACCESS: &str = "
        SELECT CASE WHEN credentials_format = 'envelope_v1' THEN encode(credentials_encrypted, 'base64') END AS envelope,
          CASE WHEN credentials_format <> 'envelope_v1' THEN pgp_sym_decrypt(credentials_encrypted, $2) END AS plain
        FROM integration_connections WHERE id = $1";
    const STATUS: &str = "
        UPDATE integration_connections SET status = $2, error_message = $3, updated_at = now() WHERE id = $1";
    let found = if is_uuid(&id) { app.db.one(QUERY, params![&id]).await? } else { None };
    let Some(found) = found else { return fail(404, "Connection not found") };
    let workspace = found["workspace_id"].as_str().unwrap_or_default();
    role(&app, workspace, user).await?;
    // What it says may name the account of who connected it.
    if found["scope"] == "user" && found["user_id"] != user.to_string() {
        return fail(404, "Connection not found");
    }
    let integration = found["integration_id"].as_str().unwrap_or_default();
    let Some(one) = find(integration) else { return fail(404, "Integration definition not found") };

    let access = async {
        let row = app.db.one(ACCESS, params![&id, &app.vault.passphrase]).await?.unwrap_or_default();
        let text = app.vault.read(&app.db, workspace, &row).await?.unwrap_or_default();
        Ok::<Value, Failure>(serde_json::from_str(&text)?)
    };
    let (valid, message) = match access.await {
        Ok(access) if !access.is_null() => {
            let kind = one["authType"].as_str().unwrap_or_default();
            attempt(&app, integration, kind, &access).await.unwrap_or_else(|why| (false, why))
        }
        _ => (false, "Credentials not found or corrupted".into()),
    };
    let status = if valid { "active" } else { "error" };
    app.db.all(STATUS, params![&id, status, (!valid).then_some(&*message)]).await?;
    data(json!({ "success": valid, "message": message, "integrationId": integration }))
}
