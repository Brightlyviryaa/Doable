//! Which AI a workspace uses: its defaults, the choices of its members, and
//! accounts of GitHub Copilot.

use std::{collections::HashMap, sync::LazyLock};

use axum::extract::{Path, Query, State};
use rigo_common::db::{Access, project_access};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{check_admin, check_member};
use crate::{
    Shared,
    db::{array, is_duplicate, json as jsonb},
    http::{Answer, Failure, Json, User, answer, data, fail, refuse},
    params,
    providers::Denied,
    zod::{self, Bool, Schema, list, object, one_of, text, uuid},
};

const SOURCES: &[&str] = &["copilot", "custom"];
const FRAMEWORKS: &[&str] =
    &["vite-react", "nextjs-app", "nuxt", "sveltekit", "astro", "hono", "fastapi", "django"];

fn id() -> Schema {
    uuid().nullish()
}

fn model() -> Schema {
    text().max(100).nullish()
}

static DEFAULTS: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("defaultSource", one_of(SOURCES).optional()),
        ("defaultCopilotAccountId", id()),
        ("defaultCopilotModel", model()),
        ("defaultProviderId", id()),
        ("defaultProviderModel", model()),
        ("suggestionSource", one_of(SOURCES).optional()),
        ("suggestionCopilotAccountId", id()),
        ("suggestionCopilotModel", model()),
        ("suggestionProviderId", id()),
        ("suggestionProviderModel", model()),
        ("enforceAi", Bool.optional()),
        ("enforcedCopilotAccountId", id()),
        ("enforcedProviderId", id()),
        ("enforcedModel", model()),
        ("showModelSelector", Bool.optional()),
        ("defaultFrameworkId", one_of(FRAMEWORKS).nullish()),
    ])
});
static CHOICES: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("source", one_of(SOURCES).optional()),
        ("copilotAccountId", id()),
        ("copilotModel", model()),
        ("providerId", id()),
        ("providerModel", model()),
        ("suggestionSource", one_of(SOURCES).optional()),
        ("suggestionCopilotAccountId", id()),
        ("suggestionCopilotModel", model()),
        ("suggestionProviderId", id()),
        ("suggestionProviderModel", model()),
    ])
});
static COPY: LazyLock<Schema> = LazyLock::new(|| object([("targetUserIds", list(uuid()).min(1).max(100))]));
static ACCOUNT: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("label", text().min(1).max(100)),
        ("githubToken", text().min(1)),
        ("scope", one_of(SCOPES).default("user")),
    ])
});
static ACCOUNT_CHANGE: LazyLock<Schema> = LazyLock::new(|| {
    object([("label", text().min(1).max(100).optional()), ("githubToken", text().min(1).optional())])
});
/// Shared with the workspace, or of one member.
pub(super) const SCOPES: &[&str] = &["workspace", "user"];

/// Adds rows, or changes the columns that are in `$changes`, which is JSON.
/// Other columns keep what they have.
macro_rules! save {
    ($table:literal, $keys:literal, $from:literal, $changes:literal, $start:literal, $rows:literal, $set:literal, $($column:literal),+) => {
        concat!(
            "INSERT INTO ", $table, " (", $keys, $(", ", $column,)+ ") SELECT ", $from, $(", new.", $column,)+
            " FROM jsonb_populate_record(NULL::", $table, ", '", $start, "'::jsonb || ", $changes, "::jsonb) new",
            $rows, " DO UPDATE SET ", $set,
            $(", ", $column, " = CASE WHEN ", $changes, "::jsonb ? '", $column, "' THEN EXCLUDED.", $column,
              " ELSE ", $table, ".", $column, " END",)+
            " RETURNING ", $table, ".*"
        )
    };
}

/// Changes the defaults of a workspace, given as columns.
pub(crate) async fn save_defaults(
    app: &Shared,
    workspace: &str,
    user: Uuid,
    changes: Map<String, Value>,
) -> Result<Option<Value>, Failure> {
    const QUERY: &str = save!(
        "workspace_ai_settings", "workspace_id, updated_by", "$1::uuid, $2::uuid", "$3",
        r#"{"default_source": "copilot", "suggestion_source": "copilot", "enforce_ai": false, "show_model_selector": false}"#,
        " WHERE true ON CONFLICT (workspace_id)", "updated_by = EXCLUDED.updated_by",
        "default_source", "default_copilot_account_id", "default_copilot_model", "default_provider_id",
        "default_provider_model", "suggestion_source", "suggestion_copilot_account_id", "suggestion_copilot_model",
        "suggestion_provider_id", "suggestion_provider_model", "enforce_ai", "enforced_copilot_account_id",
        "enforced_provider_id", "enforced_model", "show_model_selector", "default_framework_id"
    );
    let changes = Value::from(without_orphans(changes));
    Ok(app.db.one(QUERY, params![workspace, user, jsonb(&changes)]).await?)
}

/// Changes what members have chosen, given as columns.
pub(super) async fn save_choices(
    app: &Shared,
    workspace: &str,
    members: &[&str],
    changes: Map<String, Value>,
) -> Result<Vec<Value>, Failure> {
    const QUERY: &str = save!(
        "user_ai_preferences", "workspace_id, user_id", "$1::uuid, member.user_id", "$3",
        r#"{"source": "copilot", "suggestion_source": "copilot"}"#,
        ", workspace_members member WHERE member.workspace_id = $1 AND member.user_id = ANY($2)
          ON CONFLICT (workspace_id, user_id)",
        "updated_at = now()",
        "source", "copilot_account_id", "copilot_model", "provider_id", "provider_model", "suggestion_source",
        "suggestion_copilot_account_id", "suggestion_copilot_model", "suggestion_provider_id",
        "suggestion_provider_model"
    );
    let changes = Value::from(without_orphans(changes));
    Ok(app.db.all(QUERY, params![workspace, array(members), jsonb(&changes)]).await?)
}

/// Without a provider, there is no model of it.
fn without_orphans(mut changes: Map<String, Value>) -> Map<String, Value> {
    for prefix in ["", "default_", "suggestion_"] {
        if changes.get(&format!("{prefix}provider_id")).is_some_and(Value::is_null) {
            changes.insert(format!("{prefix}provider_model"), Value::Null);
        }
    }
    changes
}

/// `defaultSource` is kept in `default_source`.
fn columns(body: Value) -> Map<String, Value> {
    let name = |name: String| {
        let letter = |c: char| if c.is_ascii_uppercase() { format!("_{}", c.to_ascii_lowercase()) } else { c.into() };
        name.chars().map(letter).collect()
    };
    let Value::Object(fields) = body else { return Map::new() };
    fields.into_iter().map(|(field, value)| (name(field), value)).collect()
}

/// Whether the accounts and providers may be used: they are shared with the
/// workspace, or are of the one who chooses them.
async fn are_available(
    app: &Shared,
    workspace: &str,
    owner: Option<Uuid>,
    changes: &Map<String, Value>,
) -> Result<bool, Failure> {
    const QUERY: &str = "
        SELECT 1 AS missing FROM unnest($2::uuid[]) AS wanted (id) WHERE NOT EXISTS (
          SELECT FROM github_copilot_accounts account WHERE account.id = wanted.id AND workspace_id = $1
            AND (scope = 'workspace' OR owner_user_id = $4))
        UNION ALL
        SELECT 1 FROM unnest($3::uuid[]) AS wanted (id) WHERE NOT EXISTS (
          SELECT FROM ai_providers provider WHERE provider.id = wanted.id AND workspace_id = $1
            AND (scope = 'workspace' OR owner_user_id = $4))
        LIMIT 1";
    let ids = |end: &str| {
        array(&changes.iter().filter(|(name, _)| name.ends_with(end)).filter_map(|(_, id)| id.as_str()).collect::<Vec<_>>())
    };
    let missing = params![workspace, ids("copilot_account_id"), ids("provider_id"), owner];
    Ok(app.db.one(QUERY, missing).await?.is_none())
}

pub(super) async fn defaults_of(app: &Shared, workspace: &str) -> Result<Option<Value>, Failure> {
    Ok(app.db.one("SELECT * FROM workspace_ai_settings WHERE workspace_id = $1", params![workspace]).await?)
}

pub(super) async fn choices_of(app: &Shared, workspace: &str, user: Uuid) -> Result<Option<Value>, Failure> {
    const QUERY: &str = "SELECT * FROM user_ai_preferences WHERE workspace_id = $1 AND user_id = $2";
    Ok(app.db.one(QUERY, params![workspace, user]).await?)
}

pub async fn defaults(State(app): State<Shared>, User(user): User, Path(workspace): Path<String>) -> Answer {
    check_member(&app, &workspace, user).await?;
    data(defaults_of(&app, &workspace).await?.unwrap_or_else(|| {
        json!({
            "workspace_id": workspace, "default_source": "copilot", "default_copilot_account_id": null,
            "default_copilot_model": null, "default_provider_id": null, "default_provider_model": null,
            "default_model": null, "suggestion_source": "copilot", "suggestion_copilot_account_id": null,
            "suggestion_copilot_model": null, "suggestion_provider_id": null, "suggestion_provider_model": null,
            "suggestion_model": null, "enforce_ai": false, "enforced_copilot_account_id": null,
            "enforced_provider_id": null, "enforced_model": null, "show_model_selector": false,
            "default_framework_id": null, "updated_by": null,
        })
    }))
}

pub async fn update_defaults(
    State(app): State<Shared>,
    User(user): User,
    Path(workspace): Path<String>,
    body: Json,
) -> Answer {
    let changes = columns(body.validated(&DEFAULTS)?);
    check_admin(&app, &workspace, user).await?;
    if !are_available(&app, &workspace, None, &changes).await? {
        return refuse(400, json!({
            "error": "invalid_provider_scope",
            "message": "Workspace defaults can only use workspace-shared providers or GitHub accounts. \
                Add a workspace-shared provider in the Connections tab, or set this as a Personal Override instead.",
        }));
    }
    data(save_defaults(&app, &workspace, user, changes).await?)
}

pub async fn my_choices(State(app): State<Shared>, User(user): User, Path(workspace): Path<String>) -> Answer {
    check_member(&app, &workspace, user).await?;
    let settings = defaults_of(&app, &workspace).await?.unwrap_or_default();
    data(json!({
        "preferences": choices_of(&app, &workspace, user).await?,
        "enforcement": {
            "enforce_ai": settings["enforce_ai"] == true,
            "enforced_copilot_account_id": settings["enforced_copilot_account_id"],
            "enforced_provider_id": settings["enforced_provider_id"],
            "enforced_model": settings["enforced_model"],
        },
    }))
}

async fn choose(app: &Shared, workspace: &str, member: Uuid, changes: Map<String, Value>) -> Answer {
    if !are_available(app, workspace, Some(member), &changes).await? {
        return fail(400, "This provider or GitHub account is not available to this member");
    }
    data(save_choices(app, workspace, &[&member.to_string()], changes).await?.pop())
}

pub async fn update_my_choices(
    State(app): State<Shared>,
    User(user): User,
    Path(workspace): Path<String>,
    body: Json,
) -> Answer {
    let changes = columns(body.validated(&CHOICES)?);
    check_member(&app, &workspace, user).await?;
    if defaults_of(&app, &workspace).await?.is_some_and(|settings| settings["enforce_ai"] == true) {
        return fail(403, "AI model is enforced by workspace admin");
    }
    choose(&app, &workspace, user, changes).await
}

pub async fn allocations(State(app): State<Shared>, User(user): User, Path(workspace): Path<String>) -> Answer {
    check_admin(&app, &workspace, user).await?;
    const QUERY: &str = "
        SELECT member.user_id, users.email, users.display_name, users.avatar_url, member.role, chosen.source,
          chosen.copilot_account_id, account.label AS copilot_account_label, chosen.copilot_model,
          chosen.provider_id, provider.label AS provider_label, provider.provider_type, chosen.provider_model,
          chosen.model, chosen.updated_at AS preference_updated_at
        FROM workspace_members member
        JOIN users ON users.id = member.user_id
        LEFT JOIN user_ai_preferences chosen
          ON chosen.workspace_id = member.workspace_id AND chosen.user_id = member.user_id
        LEFT JOIN github_copilot_accounts account ON account.id = chosen.copilot_account_id
        LEFT JOIN ai_providers provider ON provider.id = chosen.provider_id
        WHERE member.workspace_id = $1
        ORDER BY array_position('{owner,admin,member,viewer}', member.role::text), member.joined_at";
    data(app.db.all(QUERY, params![workspace]).await?)
}

pub async fn allocate(
    State(app): State<Shared>,
    User(user): User,
    Path((workspace, member)): Path<(String, String)>,
    body: Json,
) -> Answer {
    let mut changes = columns(body.validated(&CHOICES)?);
    check_admin(&app, &workspace, user).await?;
    let member = member.parse::<Uuid>().ok();
    let Some(member) = member.filter(|_| zod::is_uuid(&workspace)) else {
        return fail(400, "Target user is not a workspace member");
    };
    if app.db.member(&workspace, member).await?.is_none() {
        return fail(400, "Target user is not a workspace member");
    }
    // What was chosen of the other source goes away.
    let others = match changes.get("source").and_then(Value::as_str) {
        Some("copilot") => ["provider_id", "provider_model"].as_slice(),
        Some(_) => &["copilot_account_id", "copilot_model"],
        None => &[],
    };
    for name in others {
        changes.entry(*name).or_insert(Value::Null);
    }
    choose(&app, &workspace, member, changes).await
}

pub async fn forget_allocation(
    State(app): State<Shared>,
    User(user): User,
    Path((workspace, member)): Path<(String, String)>,
) -> Answer {
    check_admin(&app, &workspace, user).await?;
    forget_choices(&app, &workspace, &member).await?;
    data(json!({ "userId": member, "reset": true }))
}

pub(super) async fn forget_choices(app: &Shared, workspace: &str, member: &str) -> Result<(), Failure> {
    if zod::is_uuid(member) {
        const QUERY: &str = "DELETE FROM user_ai_preferences WHERE workspace_id = $1 AND user_id = $2";
        app.db.all(QUERY, params![workspace, member]).await?;
    }
    Ok(())
}

/// What a user works with, to give to others: their own choice, or the
/// workspace's defaults.
pub(super) async fn choices_to_copy(app: &Shared, workspace: &str, user: Uuid) -> Result<Map<String, Value>, Failure> {
    const COLUMNS: [&str; 5] = ["source", "copilot_account_id", "copilot_model", "provider_id", "provider_model"];
    let (from, prefix) = match choices_of(app, workspace, user).await? {
        Some(chosen) if COLUMNS[1..].iter().any(|name| !chosen[*name].is_null()) => (chosen, ""),
        _ => (defaults_of(app, workspace).await?.unwrap_or_default(), "default_"),
    };
    let mut choices = Map::new();
    for name in COLUMNS {
        choices.insert(name.into(), from[format!("{prefix}{name}")].clone());
        let name = format!("suggestion_{name}");
        choices.insert(name.clone(), from[&name].clone());
    }
    for name in ["source", "suggestion_source"] {
        if choices[name].is_null() {
            choices[name] = "copilot".into();
        }
    }
    Ok(choices)
}

pub async fn copy_mine(
    State(app): State<Shared>,
    User(user): User,
    Path(workspace): Path<String>,
    body: Json,
) -> Answer {
    let body = body.validated(&COPY)?;
    check_admin(&app, &workspace, user).await?;
    let choices = choices_to_copy(&app, &workspace, user).await?;
    if !are_available(&app, &workspace, None, &choices).await? {
        return fail(400, "You use a personal provider or GitHub account, which others cannot use");
    }
    let members: Vec<_> = body["targetUserIds"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let updated = save_choices(&app, &workspace, &members, choices).await?.len();
    data(json!({ "updated": updated }))
}

/// Whether someone may see what AI there is to use: a member, or someone who
/// works on the given project of the workspace.
pub(super) async fn check_reader(
    app: &Shared,
    workspace: &str,
    user: Uuid,
    asked: &HashMap<String, String>,
) -> Result<(), Failure> {
    let project = asked.get("projectId").filter(|id| zod::is_uuid(id)).and_then(|id| id.parse::<Uuid>().ok());
    if let Some(project) = project.filter(|_| zod::is_uuid(workspace)) {
        const QUERY: &str = "SELECT id FROM projects WHERE id = $1 AND workspace_id = $2 AND deleted_at IS NULL";
        if app.db.one(QUERY, params![project, workspace]).await?.is_some()
            && !matches!(project_access(app.db.pool(), project, user).await?, Access::None)
        {
            return Ok(());
        }
    }
    check_member(app, workspace, user).await
}

pub async fn effective(
    State(app): State<Shared>,
    User(user): User,
    Path(workspace): Path<String>,
    Query(asked): Query<HashMap<String, String>>,
) -> Answer {
    check_reader(&app, &workspace, user, &asked).await?;
    const QUERY: &str = "
        SELECT ai.enforce_ai, ai.enforced_copilot_account_id, ai.enforced_provider_id, ai.enforced_model,
          ai.show_model_selector, ai.default_source, ai.default_copilot_account_id, ai.default_copilot_model,
          ai.default_provider_id, ai.default_provider_model, ai.suggestion_source, ai.suggestion_copilot_account_id,
          ai.suggestion_copilot_model, ai.suggestion_provider_id, ai.suggestion_provider_model,
          chosen.source AS user_source, chosen.copilot_account_id AS user_copilot_account_id,
          chosen.copilot_model AS user_copilot_model, chosen.provider_id AS user_provider_id,
          chosen.provider_model AS user_provider_model, chosen.suggestion_source AS user_suggestion_source,
          chosen.suggestion_copilot_account_id AS user_suggestion_copilot_account_id,
          chosen.suggestion_copilot_model AS user_suggestion_copilot_model,
          chosen.suggestion_provider_id AS user_suggestion_provider_id,
          chosen.suggestion_provider_model AS user_suggestion_provider_model
        FROM workspace_ai_settings ai
        LEFT JOIN user_ai_preferences chosen ON chosen.workspace_id = ai.workspace_id AND chosen.user_id = $2
        WHERE ai.workspace_id = $1";
    data(app.db.one(QUERY, params![workspace, user]).await?.unwrap_or_else(|| {
        json!({
            "enforce_ai": false, "enforced_copilot_account_id": null, "enforced_provider_id": null,
            "enforced_model": null, "show_model_selector": false, "default_source": "copilot",
            "default_copilot_account_id": null, "default_copilot_model": null, "default_provider_id": null,
            "default_provider_model": null, "suggestion_source": "copilot", "suggestion_copilot_account_id": null,
            "suggestion_copilot_model": null, "suggestion_provider_id": null, "suggestion_provider_model": null,
            "user_source": null, "user_copilot_account_id": null, "user_copilot_model": null,
            "user_provider_id": null, "user_provider_model": null, "user_suggestion_source": null,
            "user_suggestion_copilot_account_id": null, "user_suggestion_copilot_model": null,
            "user_suggestion_provider_id": null, "user_suggestion_provider_model": null,
        })
    }))
}

/// Refuses changes to an account or provider: a shared one is for admins, a
/// personal one for its owner. To others it does not exist.
pub(super) async fn check_owner(
    app: &Shared,
    workspace: &str,
    user: Uuid,
    row: Option<&Value>,
    missing: &str,
) -> Result<(), Failure> {
    match row {
        Some(row) if row["workspace_id"] != workspace => fail(404, missing),
        Some(row) if row["scope"] == "workspace" => check_admin(app, workspace, user).await,
        Some(row) if row["owner_user_id"] == user.to_string() => check_member(app, workspace, user).await,
        _ => fail(404, missing),
    }
}

/// Whoever may add one: admins for the workspace, members for themselves.
/// Answers who owns it.
pub(super) async fn check_scope(
    app: &Shared,
    workspace: &str,
    user: Uuid,
    scope: &Value,
) -> Result<Option<Uuid>, Failure> {
    if scope == "workspace" {
        return check_admin(app, workspace, user).await.map(|()| None);
    }
    check_member(app, workspace, user).await.map(|()| Some(user))
}

const NO_ACCOUNT: &str = "Account not found";

async fn find_account(app: &Shared, workspace: &str, id: &str, user: Uuid) -> Result<(), Failure> {
    const QUERY: &str = "SELECT workspace_id, scope, owner_user_id FROM github_copilot_accounts WHERE id = $1";
    let row = if zod::is_uuid(id) { app.db.one(QUERY, params![id]).await? } else { None };
    check_owner(app, workspace, user, row.as_ref(), NO_ACCOUNT).await
}

/// Those of the workspace, and those of the user.
pub(super) async fn list_accounts(app: &Shared, workspace: &str, user: Option<Uuid>) -> Result<Vec<Value>, Failure> {
    const QUERY: &str = "
        SELECT id, workspace_id, label, github_login, github_id, is_valid, added_by, scope, owner_user_id,
          created_at, updated_at
        FROM github_copilot_accounts
        WHERE workspace_id = $1 AND (scope = 'workspace' OR owner_user_id = $2)
        ORDER BY scope, created_at";
    Ok(app.db.all(QUERY, params![workspace, user]).await?)
}

pub async fn accounts(State(app): State<Shared>, User(user): User, Path(workspace): Path<String>) -> Answer {
    check_member(&app, &workspace, user).await?;
    data(list_accounts(&app, &workspace, Some(user)).await?)
}

pub(super) fn without_secrets(mut row: Value) -> Value {
    if let Some(fields) = row.as_object_mut() {
        fields.retain(|name, _| !name.starts_with("encrypted_"));
    }
    row
}

pub async fn add_account(
    State(app): State<Shared>,
    User(user): User,
    Path(workspace): Path<String>,
    body: Json,
) -> Answer {
    let body = body.validated(&ACCOUNT)?;
    let owner = check_scope(&app, &workspace, user, &body["scope"]).await?;
    let token = body["githubToken"].as_str().unwrap_or_default();
    let github = match app.ai.github_user(token).await {
        Ok(github) => github,
        Err(Denied::GitHub(Some(_))) => return fail(400, "Invalid GitHub token"),
        Err(_) => return fail(400, "Failed to validate GitHub token"),
    };
    match app.ai.copilot(token).await {
        Err(Denied::NoModels) => {
            return fail(400, "GitHub token is valid but has no Copilot access. Check your Copilot subscription.");
        }
        Err(Denied::NotAllowed) => return fail(
            400,
            "GitHub token works but Copilot API access is denied. Re-authorize with Copilot scopes or check your subscription.",
        ),
        Err(Denied::Unknown(error)) => tracing::warn!("could not check for Copilot: {error}"),
        _ => {}
    }
    const QUERY: &str = "
        INSERT INTO github_copilot_accounts
          (workspace_id, label, github_login, github_id, encrypted_token, added_by, scope, owner_user_id)
        VALUES ($1, $2, $3, $4, pgp_sym_encrypt($5, $6)::text, $7, $8, $9)
        RETURNING *";
    let values = params![
        workspace, body["label"].as_str(), github["login"].as_str(), github["id"].as_i64(), token,
        &app.ai.passphrase, user, body["scope"].as_str(), owner,
    ];
    match app.db.one(QUERY, values).await {
        Ok(row) => answer(201, json!({ "data": without_secrets(row.unwrap_or_default()) })),
        Err(error) if is_duplicate(&error) => fail(409, "This GitHub account is already connected"),
        Err(error) => Err(error.into()),
    }
}

pub async fn update_account(
    State(app): State<Shared>,
    User(user): User,
    Path((workspace, id)): Path<(String, String)>,
    body: Json,
) -> Answer {
    let body = body.validated(&ACCOUNT_CHANGE)?;
    find_account(&app, &workspace, &id, user).await?;
    const QUERY: &str = "
        UPDATE github_copilot_accounts SET label = coalesce($2, label),
          encrypted_token = coalesce(pgp_sym_encrypt($3, $4)::text, encrypted_token),
          is_valid = is_valid OR $3 IS NOT NULL
        WHERE id = $1 RETURNING *";
    let values = params![&id, body["label"].as_str(), body["githubToken"].as_str(), &app.ai.passphrase];
    match app.db.one(QUERY, values).await? {
        Some(row) => data(without_secrets(row)),
        None => fail(404, NO_ACCOUNT),
    }
}

pub async fn remove_account(
    State(app): State<Shared>,
    User(user): User,
    Path((workspace, id)): Path<(String, String)>,
) -> Answer {
    find_account(&app, &workspace, &id, user).await?;
    app.db.all("DELETE FROM github_copilot_accounts WHERE id = $1", params![&id]).await?;
    data(json!({ "id": id, "deleted": true }))
}

pub async fn check_account(
    State(app): State<Shared>,
    User(user): User,
    Path((workspace, id)): Path<(String, String)>,
) -> Answer {
    find_account(&app, &workspace, &id, user).await?;
    const TOKEN: &str = "
        SELECT pgp_sym_decrypt(encrypted_token::bytea, $2) AS token FROM github_copilot_accounts WHERE id = $1";
    let row = app.db.one(TOKEN, params![&id, &app.ai.passphrase]).await?.unwrap_or_default();
    let Some(token) = row["token"].as_str() else { return fail(404, NO_ACCOUNT) };

    let result = match app.ai.github_user(token).await {
        Ok(_) => app.ai.copilot(token).await,
        Err(denied) => Err(denied),
    };
    // Not being able to ask says nothing about the account.
    let (valid, status, error) = match result {
        Ok(()) => (Some(true), 200, None),
        Err(Denied::GitHub(Some(status @ (401 | 403)))) => {
            (Some(false), status, Some("GitHub token is invalid or expired".to_owned()))
        }
        Err(Denied::GitHub(status)) => (None, status.unwrap_or(0), Some("Connection check failed".into())),
        Err(Denied::NoModels) => {
            (Some(false), 200, Some("No models available — Copilot access may be restricted".into()))
        }
        Err(Denied::NotAllowed) => (Some(false), 200, Some(
            "GitHub token works but Copilot API access is denied. Check your Copilot subscription or re-authorize with Copilot scopes.".into(),
        )),
        Err(Denied::Unknown(error)) => (None, 200, Some(error.to_string())),
    };
    if let Some(valid) = valid {
        const QUERY: &str = "UPDATE github_copilot_accounts SET is_valid = $2 WHERE id = $1";
        app.db.all(QUERY, params![&id, valid]).await?;
    }
    let mut checked = json!({ "valid": valid == Some(true), "status": status });
    if let Some(error) = error {
        checked["error"] = error.into();
    }
    data(checked)
}
