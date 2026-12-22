//! Environment variables of workspaces and projects.

use std::{collections::HashMap, sync::LazyLock};

use axum::extract::{Path, Query, State};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{check_member, find_project, open_project};
use crate::{
    Shared,
    db::is_duplicate,
    http::{Answer, Failure, Json, User, answer, data, fail},
    params,
    zod::{Bool, Rule, Schema, object, one_of, text},
};

const TARGETS: &[&str] = &["development", "preview", "production", "all"];

fn is_name(text: &str) -> bool {
    !text.starts_with(|c: char| c.is_ascii_digit())
        && !text.is_empty()
        && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn name(message: &'static str) -> Schema {
    text().min(1).max(255).rule(Rule::Pattern(is_name, message))
}

static CREATE: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("key", name("Must be a valid env var name")),
        ("value", text().max(10_000)),
        ("isSecret", Bool.default(true)),
        ("target", one_of(TARGETS).default("all")),
        ("description", text().max(500).default("")),
    ])
});

static UPDATE: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("key", name("Invalid").optional()),
        ("value", text().max(10_000).optional()),
        ("isSecret", Bool.optional()),
        ("target", one_of(TARGETS).optional()),
        ("description", text().max(500).optional()),
    ])
});

/// Whose variables a request is about: a workspace's own, or a project's.
struct Owner {
    workspace: String,
    project: Option<String>,
}

impl Owner {
    async fn workspace(app: &Shared, workspace: String, user: Uuid) -> Result<Self, Failure> {
        check_member(app, &workspace, user).await?;
        Ok(Self { workspace, project: None })
    }

    async fn project(app: &Shared, project: String, user: Uuid) -> Result<Self, Failure> {
        let workspace = find_project(app, &project).await?;
        check_member(app, &workspace, user).await?;
        Ok(Self { workspace, project: Some(project) })
    }

    async fn list(&self, app: &Shared) -> Answer {
        const QUERY: &str = "
            SELECT id, workspace_id, project_id, scope, key, is_secret, target, description, created_by,
              created_at, updated_at
            FROM env_vars WHERE workspace_id = $1 AND project_id IS NOT DISTINCT FROM $2 ORDER BY key, target";
        data(app.db.all(QUERY, params![&self.workspace, self.project.as_deref()]).await?)
    }

    /// The format and content to store: `envelope_v1` is only for workspaces.
    async fn encrypt(&self, app: &Shared, value: &str) -> Result<(&'static str, String), Failure> {
        if app.vault.envelope && self.project.is_none() {
            return Ok(("envelope_v1", app.vault.encrypt(&app.db, &self.workspace, value).await?));
        }
        Ok(("pgp_sym", value.to_owned()))
    }

    async fn create(&self, app: &Shared, user: Uuid, body: &Value) -> Answer {
        let (format, value) = self.encrypt(app, body["value"].as_str().unwrap_or_default()).await?;
        const QUERY: &str = "
            INSERT INTO env_vars (workspace_id, project_id, scope, key, value_encrypted, credentials_format,
              is_secret, target, description, created_by)
            VALUES ($1, $2, CASE WHEN $2::uuid IS NULL THEN 'workspace' ELSE 'project' END, $3,
              CASE WHEN $4 = 'envelope_v1' THEN decode($5, 'base64') ELSE pgp_sym_encrypt($5, $6) END, $4,
              $7, $8, $9, $10)
            RETURNING id, workspace_id, project_id, scope, key, is_secret, target, description, created_by,
              created_at, updated_at";
        let [key, target] = ["key", "target"].map(|name| body[name].as_str().unwrap_or_default());
        let values = params![
            &self.workspace,
            self.project.as_deref(),
            key,
            format,
            value,
            &app.vault.passphrase,
            body["isSecret"].as_bool(),
            target,
            body["description"].as_str(),
            user,
        ];
        match app.db.one(QUERY, values).await {
            Ok(row) => answer(201, json!({ "data": row })),
            Err(error) if is_duplicate(&error) => {
                fail(409, &format!("Variable \"{key}\" already exists for target \"{target}\""))
            }
            Err(error) => Err(error.into()),
        }
    }

    async fn update(&self, app: &Shared, id: &str, body: &Value) -> Answer {
        let id = variable(id)?;
        let (format, value) = match body["value"].as_str() {
            Some(value) => self.encrypt(app, value).await.map(|(format, value)| (Some(format), Some(value)))?,
            None => (None, None),
        };
        const QUERY: &str = "
            UPDATE env_vars SET
              key = coalesce($4, key),
              value_encrypted = CASE $5
                WHEN 'envelope_v1' THEN decode($6, 'base64')
                WHEN 'pgp_sym' THEN pgp_sym_encrypt($6, $7)
                ELSE value_encrypted END,
              credentials_format = coalesce($5, credentials_format),
              is_secret = coalesce($8, is_secret),
              target = coalesce($9, target),
              description = coalesce($10, description),
              updated_at = now()
            WHERE id = $1 AND workspace_id = $2 AND project_id IS NOT DISTINCT FROM $3
            RETURNING id, workspace_id, project_id, scope, key, is_secret, target, description, created_by,
              created_at, updated_at";
        let values = params![
            id,
            &self.workspace,
            self.project.as_deref(),
            body["key"].as_str(),
            format,
            value,
            &app.vault.passphrase,
            body["isSecret"].as_bool(),
            body["target"].as_str(),
            body["description"].as_str(),
        ];
        match app.db.one(QUERY, values).await {
            Ok(Some(row)) => data(row),
            Ok(None) => fail(404, "Not found"),
            Err(error) if is_duplicate(&error) => fail(409, "A variable with this name and target already exists"),
            Err(error) => Err(error.into()),
        }
    }

    async fn remove(&self, app: &Shared, id: &str) -> Answer {
        const QUERY: &str = "
            DELETE FROM env_vars WHERE id = $1 AND workspace_id = $2 AND project_id IS NOT DISTINCT FROM $3
            RETURNING id";
        let values = params![variable(id)?, &self.workspace, self.project.as_deref()];
        match app.db.one(QUERY, values).await? {
            Some(_) => answer(200, json!({ "success": true })),
            None => fail(404, "Not found"),
        }
    }
}

/// What is not an id is not found either.
fn variable(id: &str) -> Result<Uuid, Failure> {
    id.parse().or_else(|_| fail(404, "Not found"))
}

type One = Path<String>;
type Two = Path<(String, String)>;

pub async fn list_workspace(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    Owner::workspace(&app, id, user).await?.list(&app).await
}

pub async fn create_workspace(State(app): State<Shared>, User(user): User, Path(id): One, body: Json) -> Answer {
    let body = body.validated(&CREATE)?;
    Owner::workspace(&app, id, user).await?.create(&app, user, &body).await
}

pub async fn update_workspace(
    State(app): State<Shared>,
    User(user): User,
    Path((id, variable)): Two,
    body: Json,
) -> Answer {
    let body = body.validated(&UPDATE)?;
    Owner::workspace(&app, id, user).await?.update(&app, &variable, &body).await
}

pub async fn remove_workspace(State(app): State<Shared>, User(user): User, Path((id, variable)): Two) -> Answer {
    Owner::workspace(&app, id, user).await?.remove(&app, &variable).await
}

pub async fn list_project(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    open_project(&app, &id, user).await?;
    Owner::project(&app, id, user).await?.list(&app).await
}

pub async fn create_project(
    State(app): State<Shared>,
    User(user): User,
    Path(id): One,
    body: Json,
) -> Answer {
    open_project(&app, &id, user).await?;
    let body = body.validated(&CREATE)?;
    Owner::project(&app, id, user).await?.create(&app, user, &body).await
}

pub async fn update_project(
    State(app): State<Shared>,
    User(user): User,
    Path((id, variable)): Two,
    body: Json,
) -> Answer {
    open_project(&app, &id, user).await?;
    let body = body.validated(&UPDATE)?;
    Owner::project(&app, id, user).await?.update(&app, &variable, &body).await
}

pub async fn remove_project(
    State(app): State<Shared>,
    User(user): User,
    Path((id, variable)): Two,
) -> Answer {
    open_project(&app, &id, user).await?;
    Owner::project(&app, id, user).await?.remove(&app, &variable).await
}

/// What a project runs with: its own variables before those of the workspace.
pub(crate) async fn variables(app: &Shared, workspace: &str, project: Option<&str>, target: &str) -> Result<Map<String, Value>, Failure> {
    const QUERY: &str = "
        SELECT DISTINCT ON (key) key,
          CASE WHEN credentials_format = 'envelope_v1' THEN encode(value_encrypted, 'base64') END AS envelope,
          CASE WHEN credentials_format <> 'envelope_v1' THEN pgp_sym_decrypt(value_encrypted, $4) END AS plain
        FROM env_vars
        WHERE workspace_id = $1 AND (project_id IS NULL OR project_id = $2) AND (target = $3 OR target = 'all')
        ORDER BY key, project_id NULLS LAST";
    let mut variables = Map::new();
    for row in app.db.all(QUERY, params![workspace, project, target, &app.vault.passphrase]).await? {
        let value = app.vault.read(&app.db, workspace, &row).await?;
        if let (Some(key), Some(value)) = (row["key"].as_str(), value) {
            variables.insert(key.into(), value.into());
        }
    }
    Ok(variables)
}

pub async fn resolved(
    State(app): State<Shared>,
    User(user): User,
    Path(id): One,
    Query(query): Query<HashMap<String, String>>,
) -> Answer {
    open_project(&app, &id, user).await?;
    let owner = Owner::project(&app, id, user).await?;
    let target = query.get("target").map_or("development", String::as_str);
    data(variables(&app, &owner.workspace, owner.project.as_deref(), target).await?)
}

pub async fn value(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    const QUERY: &str = "
        SELECT workspace_id,
          CASE WHEN credentials_format = 'envelope_v1' THEN encode(value_encrypted, 'base64') END AS envelope,
          CASE WHEN credentials_format <> 'envelope_v1' THEN pgp_sym_decrypt(value_encrypted, $2) END AS plain
        FROM env_vars WHERE id = $1";
    let Some(row) = app.db.one(QUERY, params![variable(&id)?, &app.vault.passphrase]).await? else {
        return fail(404, "Not found");
    };
    let workspace = row["workspace_id"].as_str().unwrap_or_default();
    check_member(&app, workspace, user).await?;
    match app.vault.read(&app.db, workspace, &row).await? {
        Some(value) => data(value),
        None => fail(404, "Not found"),
    }
}
