//! Skills and rules for the AI, and the files that come with a skill.

use std::{collections::HashMap, sync::LazyLock};

use axum::extract::{Path, Query, State};
use rigo_common::db::{Access, project_access};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{check_member, check_project};
use crate::{
    Shared, db,
    http::{Answer, Failure, Json, User, answer, data, fail},
    limits::MAX_SKILL_BODY,
    params,
    zod::{Bool, Rule, Schema, list as list_of, object, one_of, text, uuid},
};

const SCOPES: &[&str] = &["workspace", "project", "user"];

type Params = Query<HashMap<String, String>>;
type Two = Path<(String, String)>;
type Three = Path<(String, String, String)>;
type Body = Json<MAX_SKILL_BODY>;

fn is_skill_name(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_alphanumeric())
        && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_- ".contains(&byte))
}

static CREATE: LazyLock<Schema> = LazyLock::new(|| {
    const NAME: &str = "skillName must start alphanumeric and contain only letters/numbers/-/_/space";
    object([
        ("scope", one_of(SCOPES)),
        ("skillName", text().min(1).max(200).rule(Rule::Pattern(is_skill_name, NAME))),
        ("description", text().max(500).default("")),
        ("skillContent", text().min(1)),
        ("autoInvoke", Bool.default(true)),
        ("projectId", uuid().optional()),
    ])
});

static UPDATE: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("skillContent", text().min(1).optional()),
        ("description", text().max(500).optional()),
        ("autoInvoke", Bool.optional()),
    ])
});

static FILE: LazyLock<Schema> =
    LazyLock::new(|| object([("filePath", text().min(1).max(512)), ("content", text().max(2 * 1024 * 1024))]));

static CREATE_RULE: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("scope", one_of(SCOPES)),
        ("ruleName", text().min(1).max(200)),
        ("content", text().min(1)),
        ("filePatterns", list_of(text()).default(json!([]))),
        ("projectId", uuid().optional()),
        ("userId", uuid().optional()),
    ])
});

static UPDATE_RULE: LazyLock<Schema> =
    LazyLock::new(|| object([("content", text().min(1)), ("filePatterns", list_of(text()).optional())]));

/// The project a list is narrowed to.
fn asked_project(query: &Params) -> Result<Option<Uuid>, Failure> {
    query.get("projectId").filter(|id| !id.is_empty()).map(|id| check_project(id)).transpose()
}

pub async fn list(State(app): State<Shared>, User(user): User, Path(workspace): Path<String>, query: Params) -> Answer {
    check_member(&app, &workspace, user).await?;
    const QUERY: &str = "
        SELECT * FROM context_skills
        WHERE workspace_id = $1 AND ($2::uuid IS NULL OR project_id IS NULL OR project_id = $2)
        ORDER BY scope, skill_name";
    data(app.db.all(QUERY, params![&workspace, asked_project(&query)?]).await?)
}

/// Whether someone who is not in the workspace works on this project in it.
async fn is_guest(app: &Shared, workspace: &str, project: &str, user: Uuid) -> Result<bool, Failure> {
    let Ok(project) = check_project(project) else { return Ok(false) };
    const QUERY: &str = "
        SELECT p.workspace_id = $2 AS inside, u.is_platform_admin AS admin
        FROM projects p JOIN users u ON u.id = $3
        WHERE p.id = $1 AND p.deleted_at IS NULL";
    let Some(found) = app.db.one(QUERY, params![project, workspace, user]).await? else { return Ok(false) };
    let open = found["admin"] == true || project_access(app.db.pool(), project, user).await? != Access::None;
    Ok(open && found["inside"] == true)
}

/// Names and descriptions, to complete what someone types in the chat.
pub async fn manifest(
    State(app): State<Shared>,
    User(user): User,
    Path(workspace): Path<String>,
    query: Params,
) -> Answer {
    if let Err(refused) = check_member(&app, &workspace, user).await {
        let project = query.get("projectId").map_or("", String::as_str);
        if workspace.parse::<Uuid>().is_err() || !is_guest(&app, &workspace, project, user).await? {
            return Err(refused);
        }
    }
    const QUERY: &str = "
        SELECT id, skill_name, description, scope, auto_invoke FROM context_skills
        WHERE workspace_id = $1 AND ($2::uuid IS NULL OR project_id IS NULL OR project_id = $2)
        ORDER BY scope, skill_name";
    data(app.db.all(QUERY, params![&workspace, asked_project(&query)?]).await?)
}

pub async fn create(State(app): State<Shared>, User(user): User, Path(workspace): Path<String>, body: Body) -> Answer {
    let body = body.validated(&CREATE)?;
    check_member(&app, &workspace, user).await?;
    let (scope, project) = (body["scope"].as_str(), body["projectId"].as_str());
    match (scope == Some("project"), project.is_some()) {
        (true, false) => return fail(400, "projectId is required for project-scoped skills"),
        (false, true) => return fail(400, "projectId must be omitted for non-project-scoped skills"),
        _ => {}
    }
    const QUERY: &str = "
        INSERT INTO context_skills
          (workspace_id, scope, skill_name, description, skill_content, auto_invoke, project_id, user_id)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING *";
    let values = params![
        &workspace,
        scope,
        body["skillName"].as_str(),
        body["description"].as_str(),
        body["skillContent"].as_str(),
        body["autoInvoke"].as_bool(),
        project,
        (scope == Some("user")).then_some(user),
    ];
    answer(201, json!({ "data": app.db.one(QUERY, values).await? }))
}

/// A skill of this workspace.
async fn find(app: &Shared, workspace: &str, id: &str, user: Uuid) -> Result<Value, Failure> {
    check_member(app, workspace, user).await?;
    const QUERY: &str = "SELECT scope, user_id FROM context_skills WHERE id = $1 AND workspace_id = $2";
    let skill = match id.parse::<Uuid>() {
        Ok(id) => app.db.one(QUERY, params![id, workspace]).await?,
        Err(_) => None,
    };
    skill.map_or_else(|| fail(404, "Skill not found"), Ok)
}

/// One that the user may change: a personal skill is only for its owner.
async fn find_to(app: &Shared, action: &str, workspace: &str, id: &str, user: Uuid) -> Result<(), Failure> {
    let skill = find(app, workspace, id, user).await?;
    let owner = skill["user_id"].as_str();
    if skill["scope"] == "user" && owner.is_some_and(|owner| owner != user.to_string()) {
        return fail(403, &format!("Cannot {action} another user's personal skill"));
    }
    Ok(())
}

pub async fn update(State(app): State<Shared>, User(user): User, Path((workspace, id)): Two, body: Body) -> Answer {
    let body = body.validated(&UPDATE)?;
    find_to(&app, "edit", &workspace, &id, user).await?;
    const QUERY: &str = "
        UPDATE context_skills SET
          skill_content = coalesce($2, skill_content),
          description = coalesce($3, description),
          auto_invoke = coalesce($4, auto_invoke),
          updated_at = now()
        WHERE id = $1 RETURNING *";
    let values =
        params![&id, body["skillContent"].as_str(), body["description"].as_str(), body["autoInvoke"].as_bool()];
    found(app.db.one(QUERY, values).await?, "Skill not found")
}

pub async fn remove(State(app): State<Shared>, User(user): User, Path((workspace, id)): Two) -> Answer {
    find_to(&app, "delete", &workspace, &id, user).await?;
    app.db.all("DELETE FROM context_skills WHERE id = $1", params![&id]).await?;
    data(json!({ "id": id, "deleted": true }))
}

fn found(row: Option<Value>, missing: &str) -> Answer {
    row.map_or_else(|| fail(404, missing), data)
}

/// Checks a path inside a skill's folder. `SKILL.md` is the skill itself.
fn check_path(path: &str) -> Result<(), Failure> {
    let is_part = |part: &str| {
        !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    };
    if path.len() <= 512 && path != "SKILL.md" && !path.contains("..") && path.split('/').all(is_part) {
        return Ok(());
    }
    fail(400, "Invalid file path")
}

pub async fn list_files(State(app): State<Shared>, User(user): User, Path((workspace, id)): Two) -> Answer {
    find(&app, &workspace, &id, user).await?;
    // JavaScript counts UTF-16 units: two for a character of four bytes.
    const QUERY: &str = "
        SELECT id, file_path,
          char_length(content) + (octet_length(content)
            - octet_length(regexp_replace(content, '[\\U00010000-\\U0010FFFF]', '', 'g'))) / 4 AS size,
          updated_at
        FROM context_skill_files WHERE skill_id = $1 ORDER BY file_path";
    data(app.db.all(QUERY, params![&id]).await?)
}

pub async fn read_file(State(app): State<Shared>, User(user): User, Path((workspace, id, path)): Three) -> Answer {
    find(&app, &workspace, &id, user).await?;
    let path = path.trim_end_matches('/');
    check_path(path)?;
    const QUERY: &str = "SELECT * FROM context_skill_files WHERE skill_id = $1 AND file_path = $2";
    found(app.db.one(QUERY, params![&id, path]).await?, "File not found")
}

pub async fn write_file(State(app): State<Shared>, User(user): User, Path((workspace, id)): Two, body: Body) -> Answer {
    let body = body.validated(&FILE)?;
    find_to(&app, "modify", &workspace, &id, user).await?;
    let path = body["filePath"].as_str().unwrap_or_default();
    check_path(path)?;
    const QUERY: &str = "
        INSERT INTO context_skill_files (skill_id, file_path, content) VALUES ($1, $2, $3)
        ON CONFLICT (skill_id, file_path) DO UPDATE SET content = excluded.content, updated_at = now()
        RETURNING *";
    let row = app.db.one(QUERY, params![&id, path, body["content"].as_str()]).await?;
    answer(201, json!({ "data": row }))
}

pub async fn remove_file(State(app): State<Shared>, User(user): User, Path((workspace, id, path)): Three) -> Answer {
    find_to(&app, "modify", &workspace, &id, user).await?;
    let path = path.trim_end_matches('/');
    check_path(path)?;
    const QUERY: &str = "DELETE FROM context_skill_files WHERE skill_id = $1 AND file_path = $2 RETURNING id";
    match app.db.one(QUERY, params![&id, path]).await? {
        Some(_) => data(json!({ "skillId": id, "file_path": path, "deleted": true })),
        None => fail(404, "File not found"),
    }
}

pub async fn list_rules(
    State(app): State<Shared>,
    User(user): User,
    Path(workspace): Path<String>,
    query: Params,
) -> Answer {
    check_member(&app, &workspace, user).await?;
    const QUERY: &str = "
        SELECT * FROM context_rules
        WHERE workspace_id = $1 AND ($2::uuid IS NULL OR project_id IS NULL OR project_id = $2)
        ORDER BY scope, rule_name";
    data(app.db.all(QUERY, params![&workspace, asked_project(&query)?]).await?)
}

fn patterns(body: &Value) -> Option<db::Param> {
    let patterns: Vec<_> = body["filePatterns"].as_array()?.iter().filter_map(Value::as_str).collect();
    Some(db::array(&patterns))
}

pub async fn create_rule(
    State(app): State<Shared>,
    User(user): User,
    Path(workspace): Path<String>,
    body: Body,
) -> Answer {
    let body = body.validated(&CREATE_RULE)?;
    check_member(&app, &workspace, user).await?;
    const QUERY: &str = "
        INSERT INTO context_rules (workspace_id, scope, rule_name, content, file_patterns, project_id, user_id)
        VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING *";
    let values = params![
        &workspace,
        body["scope"].as_str(),
        body["ruleName"].as_str(),
        body["content"].as_str(),
        patterns(&body),
        body["projectId"].as_str(),
        body["userId"].as_str(),
    ];
    answer(201, json!({ "data": app.db.one(QUERY, values).await? }))
}

fn rule(id: &str) -> Result<Uuid, Failure> {
    id.parse().or_else(|_| fail(404, "Rule not found"))
}

pub async fn update_rule(
    State(app): State<Shared>,
    User(user): User,
    Path((workspace, id)): Two,
    body: Body,
) -> Answer {
    let body = body.validated(&UPDATE_RULE)?;
    check_member(&app, &workspace, user).await?;
    const QUERY: &str = "
        UPDATE context_rules
        SET content = $3, file_patterns = coalesce($4, file_patterns), updated_at = now()
        WHERE id = $1 AND workspace_id = $2 RETURNING *";
    let values = params![rule(&id)?, &workspace, body["content"].as_str(), patterns(&body)];
    found(app.db.one(QUERY, values).await?, "Rule not found")
}

pub async fn remove_rule(State(app): State<Shared>, User(user): User, Path((workspace, id)): Two) -> Answer {
    check_member(&app, &workspace, user).await?;
    const QUERY: &str = "DELETE FROM context_rules WHERE id = $1 AND workspace_id = $2 RETURNING id";
    match app.db.one(QUERY, params![rule(&id)?, &workspace]).await? {
        Some(_) => data(json!({ "id": id, "deleted": true })),
        None => fail(404, "Rule not found"),
    }
}
