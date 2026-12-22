//! Environments: named sets of skills, rules, knowledge, instructions and
//! connectors that a workspace can apply.
//!
//! A workspace may change its own. It may also read and copy those applied to
//! it and those published as a template.

use std::{collections::HashMap, sync::LazyLock};

use axum::extract::{Path, Query, State};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{check_member, check_project, edit_project, find_project, open_project};
use crate::{
    App, Shared,
    http::{Answer, Failure, Json, User, answer, data, fail},
    params,
    zod::{Bool, Schema, object, text, uuid},
};

type One = Path<String>;
type Two = Path<(String, String)>;
type Three = Path<(String, String, String)>;

const MISSING: &str = "Environment not found";

static CREATE: LazyLock<Schema> = LazyLock::new(|| fields(text().min(1).max(100)));
static UPDATE: LazyLock<Schema> = LazyLock::new(|| fields(text().min(1).max(100).optional()));
static CLONE: LazyLock<Schema> = LazyLock::new(|| object([("newName", text().min(1).max(100).optional())]));
static ITEM: LazyLock<Schema> = LazyLock::new(|| object([("id", uuid())]));
static KNOWLEDGE: LazyLock<Schema> =
    LazyLock::new(|| object([("filename", text().min(1).max(255)), ("content", text().default(""))]));
static CONTENT: LazyLock<Schema> = LazyLock::new(|| object([("content", text())]));
static INSTRUCTION: LazyLock<Schema> =
    LazyLock::new(|| object([("filename", text().min(1).max(200)), ("content", text().default(""))]));
static UPDATE_INSTRUCTION: LazyLock<Schema> = LazyLock::new(|| {
    object([("filename", text().min(1).max(200).optional()), ("content", text().optional())])
});

fn fields(name: Schema) -> Schema {
    object([
        ("name", name),
        ("description", text().max(500).optional()),
        ("icon", text().max(50).optional()),
        ("color", text().max(20).optional()),
        ("isTemplate", Bool.optional()),
    ])
}

/// An environment the workspace may read.
pub(super) async fn find(app: &Shared, workspace: &str, id: &str) -> Result<Value, Failure> {
    const QUERY: &str = "
        SELECT * FROM environments e
        WHERE id = $1 AND (workspace_id = $2 OR is_template
          OR EXISTS (SELECT FROM workspace_environments WHERE workspace_id = $2 AND environment_id = e.id))";
    let found = match id.parse::<Uuid>() {
        Ok(id) => app.db.one(QUERY, params![id, workspace]).await?,
        Err(_) => None,
    };
    found.map_or_else(|| fail(404, MISSING), Ok)
}

/// Checks that an environment is the workspace's own, or answers `missing`.
async fn check_own(app: &Shared, workspace: &str, id: &str, missing: &str) -> Result<Uuid, Failure> {
    const QUERY: &str = "SELECT id FROM environments WHERE id = $1 AND workspace_id = $2";
    if let Ok(id) = id.parse::<Uuid>()
        && app.db.one(QUERY, params![id, workspace]).await?.is_some()
    {
        return Ok(id);
    }
    fail(404, missing)
}

pub async fn list(
    State(app): State<Shared>,
    User(user): User,
    Path(workspace): One,
    Query(query): Query<HashMap<String, String>>,
) -> Answer {
    check_member(&app, &workspace, user).await?;
    let given = |name: &str| query.get(name).map(String::as_str).filter(|value| !value.is_empty());
    if let Some(project) = given("projectId") {
        const QUERY: &str = "
            SELECT * FROM environments
            WHERE workspace_id = $1 AND project_id = $2 AND scope = 'project' ORDER BY name";
        return data(app.db.all(QUERY, params![&workspace, check_project(project)?]).await?);
    }
    // Those of projects are only listed when asked for.
    const QUERY: &str = "
        SELECT * FROM environments e
        WHERE (workspace_id = $1
            OR EXISTS (SELECT FROM workspace_environments WHERE workspace_id = $1 AND environment_id = e.id))
          AND CASE WHEN $2::text IS NULL THEN scope <> 'project' ELSE scope = $2 END
        ORDER BY name";
    data(app.db.all(QUERY, params![&workspace, given("scope")]).await?)
}

pub async fn templates(State(app): State<Shared>, User(_): User) -> Answer {
    data(app.db.all("SELECT * FROM environments WHERE is_template ORDER BY name", &[]).await?)
}

pub async fn create(State(app): State<Shared>, User(user): User, Path(workspace): One, body: Json) -> Answer {
    let body = body.validated(&CREATE)?;
    check_member(&app, &workspace, user).await?;
    const QUERY: &str = "
        INSERT INTO environments (workspace_id, created_by, name, description, icon, color, is_template, scope)
        VALUES ($1, $2, $3, coalesce($4, ''), coalesce($5, '🔧'), coalesce($6, 'blue'), coalesce($7, false),
          'workspace')
        RETURNING *";
    let values = params![
        &workspace,
        user,
        body["name"].as_str(),
        body["description"].as_str(),
        body["icon"].as_str(),
        body["color"].as_str(),
        body["isTemplate"].as_bool(),
    ];
    answer(201, json!({ "data": app.db.one(QUERY, values).await? }))
}

const SKILLS: &str = "
    SELECT item.*, ref.id AS ref_id
    FROM context_skills item JOIN environment_skill_refs ref ON ref.skill_id = item.id
    WHERE ref.environment_id = $1 ORDER BY item.skill_name";
const RULES: &str = "
    SELECT item.*, ref.id AS ref_id
    FROM context_rules item JOIN environment_rule_refs ref ON ref.rule_id = item.id
    WHERE ref.environment_id = $1 ORDER BY item.rule_name";
const INSTRUCTIONS: &str = "SELECT * FROM environment_instructions WHERE environment_id = $1 ORDER BY filename";
const KNOWLEDGE_FILES: &str = "SELECT * FROM environment_knowledge WHERE environment_id = $1 ORDER BY filename";
// Without the encrypted columns, which nobody can use.
const CONNECTORS: &str = "
    SELECT item.id, workspace_id, project_id, created_by, scope, name, description, transport_type, server_url,
      server_command, server_args, NULL::text AS server_env_encrypted, auth_type,
      NULL::text AS credentials_encrypted, status, capabilities_cache, last_connected_at, error_message,
      item.created_at, updated_at, ref.id AS ref_id
    FROM mcp_connectors item JOIN environment_connector_refs ref ON ref.connector_id = item.id
    WHERE ref.environment_id = $1 ORDER BY name";

pub async fn read(State(app): State<Shared>, User(user): User, Path((workspace, id)): Two) -> Answer {
    check_member(&app, &workspace, user).await?;
    let environment = find(&app, &workspace, &id).await?;
    data(complete(&app, environment).await?)
}

/// Adds what is in it.
pub(super) async fn complete(app: &Shared, mut environment: Value) -> Result<Value, Failure> {
    let id = environment["id"].as_str().unwrap_or_default().to_owned();
    for (name, ids, query) in [
        ("skills", Some("skillRefs"), SKILLS),
        ("rules", Some("ruleRefs"), RULES),
        ("instructions", None, INSTRUCTIONS),
        ("knowledge", None, KNOWLEDGE_FILES),
        ("connectors", Some("connectorRefs"), CONNECTORS),
    ] {
        let items = app.db.all(query, params![&id]).await?;
        if let Some(ids) = ids {
            environment[ids] = items.iter().map(|item| item["id"].clone()).collect();
        }
        environment[name] = items.into();
    }
    Ok(environment)
}

pub async fn update(State(app): State<Shared>, User(user): User, Path((workspace, id)): Two, body: Json) -> Answer {
    let body = body.validated(&UPDATE)?;
    check_member(&app, &workspace, user).await?;
    let id = check_own(&app, &workspace, &id, MISSING).await?;
    const QUERY: &str = "
        UPDATE environments SET
          name = coalesce($2, name),
          description = coalesce($3, description),
          icon = coalesce($4, icon),
          color = coalesce($5, color),
          is_template = coalesce($6, is_template),
          updated_at = now()
        WHERE id = $1 RETURNING *";
    let values = params![
        id,
        body["name"].as_str(),
        body["description"].as_str(),
        body["icon"].as_str(),
        body["color"].as_str(),
        body["isTemplate"].as_bool(),
    ];
    data(app.db.one(QUERY, values).await?.unwrap_or_default())
}

pub async fn remove(State(app): State<Shared>, User(user): User, Path((workspace, id)): Two) -> Answer {
    check_member(&app, &workspace, user).await?;
    let id = check_own(&app, &workspace, &id, MISSING).await?;
    app.db.all("DELETE FROM environments WHERE id = $1", params![id]).await?;
    data(json!({ "id": id.to_string(), "deleted": true }))
}

const APPLY: &str = "
    INSERT INTO workspace_environments (workspace_id, environment_id, is_default) VALUES ($1, $2, false)
    ON CONFLICT (workspace_id, environment_id) DO UPDATE SET applied_at = now()
    RETURNING *";

pub async fn apply(State(app): State<Shared>, User(user): User, Path((workspace, id)): Two) -> Answer {
    check_member(&app, &workspace, user).await?;
    find(&app, &workspace, &id).await?;
    answer(201, json!({ "data": app.db.one(APPLY, params![&workspace, &id]).await? }))
}

pub async fn unapply(State(app): State<Shared>, User(user): User, Path((workspace, id)): Two) -> Answer {
    check_member(&app, &workspace, user).await?;
    const QUERY: &str =
        "DELETE FROM workspace_environments WHERE workspace_id = $1 AND environment_id = $2 RETURNING id";
    let Ok(id) = id.parse::<Uuid>() else { return fail(404, "Not applied") };
    match app.db.one(QUERY, params![&workspace, id]).await? {
        Some(_) => data(json!({ "removed": true })),
        None => fail(404, "Not applied"),
    }
}

pub async fn set_default(State(app): State<Shared>, User(user): User, Path((workspace, id)): Two) -> Answer {
    check_member(&app, &workspace, user).await?;
    find(&app, &workspace, &id).await?;
    app.db.all(APPLY, params![&workspace, &id]).await?;
    // Not at once: there can only be one at any time.
    const CLEAR: &str = "
        UPDATE workspace_environments SET is_default = false
        WHERE workspace_id = $1 AND environment_id <> $2 AND is_default";
    const SET: &str =
        "UPDATE workspace_environments SET is_default = true WHERE workspace_id = $1 AND environment_id = $2";
    for query in [CLEAR, SET] {
        app.db.all(query, params![&workspace, &id]).await?;
    }
    data(json!({ "workspaceId": workspace, "environmentId": id, "isDefault": true }))
}

async fn copy_into(
    app: &Shared,
    id: &str,
    workspace: &str,
    user: Uuid,
    name: Option<&str>,
) -> Result<Option<Value>, Failure> {
    // Connectors hold credentials, so those of another workspace stay there.
    const QUERY: &str = "
        WITH copy AS (
          INSERT INTO environments (workspace_id, created_by, name, description, icon, color)
          SELECT $2, $3, coalesce($4, left(name, 93) || ' (Copy)'), coalesce(description, ''),
            coalesce(icon, '🔧'), coalesce(color, 'blue')
          FROM environments WHERE id = $1
          RETURNING *
        ), skills AS (
          INSERT INTO environment_skill_refs (environment_id, skill_id)
          SELECT copy.id, skill_id FROM copy, environment_skill_refs WHERE environment_id = $1
        ), rules AS (
          INSERT INTO environment_rule_refs (environment_id, rule_id)
          SELECT copy.id, rule_id FROM copy, environment_rule_refs WHERE environment_id = $1
        ), knowledge AS (
          INSERT INTO environment_knowledge (environment_id, filename, content)
          SELECT copy.id, filename, content FROM copy, environment_knowledge WHERE environment_id = $1
        ), instructions AS (
          INSERT INTO environment_instructions (environment_id, filename, content)
          SELECT copy.id, filename, content FROM copy, environment_instructions WHERE environment_id = $1
        ), connectors AS (
          INSERT INTO environment_connector_refs (environment_id, connector_id)
          SELECT copy.id, connector_id
          FROM copy, environment_connector_refs ref JOIN mcp_connectors item ON item.id = connector_id
          WHERE environment_id = $1 AND item.workspace_id = $2
        )
        SELECT * FROM copy";
    Ok(app.db.one(QUERY, params![id, workspace, user, name]).await?)
}

/// Applies a copy of an environment to a new workspace, if the user may see it.
pub(super) async fn start_with(app: &Shared, workspace: &str, id: &str, user: Uuid) -> Result<(), Failure> {
    const SEEN: &str = "
        SELECT id FROM environments e WHERE id = $1 AND (is_template OR EXISTS (
          SELECT FROM workspace_members member WHERE user_id = $2 AND (member.workspace_id = e.workspace_id
            OR EXISTS (SELECT FROM workspace_environments applied
              WHERE applied.workspace_id = member.workspace_id AND environment_id = e.id))))";
    if app.db.one(SEEN, params![id, user]).await?.is_some()
        && let Some(copy) = copy_into(app, id, workspace, user, None).await?
    {
        app.db.all(APPLY, params![workspace, copy["id"].as_str()]).await?;
    }
    Ok(())
}

pub async fn clone(State(app): State<Shared>, User(user): User, Path((workspace, id)): Two, body: Json) -> Answer {
    let body = body.validated(&CLONE)?;
    check_member(&app, &workspace, user).await?;
    find(&app, &workspace, &id).await?;
    let copy = copy_into(&app, &id, &workspace, user, body["newName"].as_str()).await?;
    answer(201, json!({ "data": copy }))
}

const CHOSEN: &str = "
    SELECT e.* FROM environments e JOIN workspace_environments used ON used.environment_id = e.id
    WHERE used.workspace_id = $1 AND used.is_default";

/// The environment new projects start with: one that was chosen, or everything
/// in the workspace.
pub async fn read_default(State(app): State<Shared>, User(user): User, Path(workspace): One) -> Answer {
    check_member(&app, &workspace, user).await?;
    if let Some(chosen) = app.db.one(CHOSEN, params![&workspace]).await? {
        return answer(200, json!({ "data": chosen, "isCustom": true }));
    }
    let all = async |query| app.db.all(query, params![&workspace]).await;
    let items = json!({
        "skills": all(
            "SELECT * FROM context_skills WHERE workspace_id = $1 AND scope = 'workspace' ORDER BY skill_name",
        ).await?,
        "rules": all(
            "SELECT * FROM context_rules WHERE workspace_id = $1 AND scope = 'workspace' ORDER BY rule_name",
        ).await?,
        "knowledge": all(
            "SELECT file.* FROM environment_knowledge file JOIN environments e ON e.id = file.environment_id
             WHERE e.workspace_id = $1 AND e.scope = 'workspace' ORDER BY file.filename",
        ).await?,
        "connectors": all(
            "SELECT id, workspace_id, project_id, created_by, scope, name, description, transport_type,
               server_url, server_command, server_args, NULL::text AS server_env_encrypted, auth_type,
               NULL::text AS credentials_encrypted, status, capabilities_cache, last_connected_at,
               error_message, created_at, updated_at
             FROM mcp_connectors WHERE workspace_id = $1 AND scope = 'workspace' ORDER BY name",
        ).await?,
    });
    answer(200, json!({ "data": null, "isCustom": false, "items": items }))
}

const OF_PROJECT: &str = "SELECT * FROM project_environments WHERE project_id = $1";

pub async fn read_of_project(State(app): State<Shared>, User(user): User, Path(project): One) -> Answer {
    open_project(&app, &project, user).await?;
    data(app.db.one(OF_PROJECT, params![&project]).await?.unwrap_or_default())
}

pub async fn set_of_project(State(app): State<Shared>, User(user): User, Path(project): One, body: Json) -> Answer {
    edit_project(&app, &project, user).await?;
    let body = body.value()?;
    let Some(id) = body["environmentId"].as_str().filter(|id| !id.is_empty()) else {
        return fail(400, "environmentId required");
    };
    let workspace = find_project(&app, &project).await?;
    // Others may be able to edit it, but not to choose for the workspace.
    check_member(&app, &workspace, user).await?;
    find(&app, &workspace, id).await?;
    const QUERY: &str = "
        INSERT INTO project_environments (project_id, environment_id) VALUES ($1, $2)
        ON CONFLICT (project_id) DO UPDATE SET environment_id = excluded.environment_id, created_at = now()
        RETURNING *";
    data(app.db.one(QUERY, params![&project, id]).await?.unwrap_or_default())
}

pub async fn clear_of_project(State(app): State<Shared>, User(user): User, Path(project): One) -> Answer {
    edit_project(&app, &project, user).await?;
    check_member(&app, &find_project(&app, &project).await?, user).await?;
    const QUERY: &str = "DELETE FROM project_environments WHERE project_id = $1 RETURNING id";
    match app.db.one(QUERY, params![&project]).await? {
        Some(_) => data(json!({ "cleared": true })),
        None => fail(404, "No project environment set"),
    }
}

/// The environment a project works with, and whose it is: its own, that of the
/// workspace, or none, which means everything in the workspace.
pub(crate) async fn chosen(
    app: &App, workspace: &str, project: Uuid,
) -> Result<Option<(Value, &'static str)>, Failure> {
    const OWN: &str = "
        SELECT e.* FROM project_environments used
        JOIN projects p ON p.id = used.project_id JOIN environments e ON e.id = used.environment_id
        WHERE p.id = $1 AND p.workspace_id = $2";
    if let Some(own) = app.db.one(OWN, params![project, workspace]).await? {
        return Ok(Some((own, "project")));
    }
    Ok(app.db.one(CHOSEN, params![workspace]).await?.map(|environment| (environment, "workspace")))
}

pub async fn effective(State(app): State<Shared>, User(user): User, Path((workspace, project)): Two) -> Answer {
    check_member(&app, &workspace, user).await?;
    match chosen(&app, &workspace, check_project(&project)?).await? {
        Some((environment, source)) => {
            data(json!({ "environment": complete(&app, environment).await?, "source": source }))
        }
        None => data(json!({ "environment": null, "source": "default" })),
    }
}

/// Skills, rules and connectors are kept elsewhere; an environment refers to
/// them.
struct Kind {
    find: &'static str,
    add: &'static str,
    remove: &'static str,
}

macro_rules! kind {
    ($items:literal, $refs:literal, $id:literal) => {
        Kind {
            find: concat!("SELECT id FROM ", $items, " WHERE id = $1 AND workspace_id = $2"),
            add: concat!(
                "INSERT INTO ", $refs, " (environment_id, ", $id, ") VALUES ($1, $2) ",
                "ON CONFLICT (environment_id, ", $id, ") DO UPDATE SET environment_id = excluded.environment_id ",
                "RETURNING *",
            ),
            remove: concat!("DELETE FROM ", $refs, " WHERE environment_id = $1 AND ", $id, " = $2 RETURNING id"),
        }
    };
}

const SKILL: Kind = kind!("context_skills", "environment_skill_refs", "skill_id");
const RULE: Kind = kind!("context_rules", "environment_rule_refs", "rule_id");
const CONNECTOR: Kind = kind!("mcp_connectors", "environment_connector_refs", "connector_id");

impl Kind {
    async fn add(self, app: Shared, user: Uuid, (workspace, id): (String, String), body: Json) -> Answer {
        let body = body.validated(&ITEM)?;
        check_member(&app, &workspace, user).await?;
        let id = check_own(&app, &workspace, &id, MISSING).await?;
        let item = body["id"].as_str();
        if app.db.one(self.find, params![item, &workspace]).await?.is_none() {
            return fail(404, "Item not found");
        }
        answer(201, json!({ "data": app.db.one(self.add, params![id, item]).await? }))
    }

    async fn remove(self, app: Shared, user: Uuid, (workspace, id, item): (String, String, String)) -> Answer {
        const MISSING: &str = "Ref not found";
        check_member(&app, &workspace, user).await?;
        let id = check_own(&app, &workspace, &id, MISSING).await?;
        let Ok(item) = item.parse::<Uuid>() else { return fail(404, MISSING) };
        removed(app.db.one(self.remove, params![id, item]).await?, MISSING)
    }
}

fn removed(row: Option<Value>, missing: &str) -> Answer {
    if row.is_none() {
        return fail(404, missing);
    }
    data(json!({ "deleted": true }))
}

pub async fn add_skill(State(app): State<Shared>, User(user): User, Path(path): Two, body: Json) -> Answer {
    SKILL.add(app, user, path, body).await
}

pub async fn remove_skill(State(app): State<Shared>, User(user): User, Path(path): Three) -> Answer {
    SKILL.remove(app, user, path).await
}

pub async fn add_rule(State(app): State<Shared>, User(user): User, Path(path): Two, body: Json) -> Answer {
    RULE.add(app, user, path, body).await
}

pub async fn remove_rule(State(app): State<Shared>, User(user): User, Path(path): Three) -> Answer {
    RULE.remove(app, user, path).await
}

pub async fn add_connector(State(app): State<Shared>, User(user): User, Path(path): Two, body: Json) -> Answer {
    CONNECTOR.add(app, user, path, body).await
}

pub async fn remove_connector(State(app): State<Shared>, User(user): User, Path(path): Three) -> Answer {
    CONNECTOR.remove(app, user, path).await
}

pub async fn list_knowledge(State(app): State<Shared>, User(user): User, Path((workspace, id)): Two) -> Answer {
    check_member(&app, &workspace, user).await?;
    find(&app, &workspace, &id).await?;
    data(app.db.all(KNOWLEDGE_FILES, params![&id]).await?)
}

async fn save_knowledge(app: &Shared, id: Uuid, name: &str, body: &Value) -> Result<Option<Value>, Failure> {
    const QUERY: &str = "
        INSERT INTO environment_knowledge (environment_id, filename, content) VALUES ($1, $2, $3)
        ON CONFLICT (environment_id, filename) DO UPDATE SET content = excluded.content, updated_at = now()
        RETURNING *";
    Ok(app.db.one(QUERY, params![id, name, body["content"].as_str()]).await?)
}

pub async fn add_knowledge(
    State(app): State<Shared>,
    User(user): User,
    Path((workspace, id)): Two,
    body: Json,
) -> Answer {
    let body = body.validated(&KNOWLEDGE)?;
    check_member(&app, &workspace, user).await?;
    let id = check_own(&app, &workspace, &id, MISSING).await?;
    let file = save_knowledge(&app, id, body["filename"].as_str().unwrap_or_default(), &body).await?;
    answer(201, json!({ "data": file }))
}

pub async fn update_knowledge(
    State(app): State<Shared>,
    User(user): User,
    Path((workspace, id, name)): Three,
    body: Json,
) -> Answer {
    let body = body.validated(&CONTENT)?;
    check_member(&app, &workspace, user).await?;
    let id = check_own(&app, &workspace, &id, MISSING).await?;
    // It is created if it is not there, so the name must be one that fits.
    if name.chars().count() > 255 {
        return fail(400, "Invalid filename");
    }
    data(save_knowledge(&app, id, &name, &body).await?.unwrap_or_default())
}

pub async fn remove_knowledge(
    State(app): State<Shared>,
    User(user): User,
    Path((workspace, id, name)): Three,
) -> Answer {
    const MISSING: &str = "Knowledge file not found";
    check_member(&app, &workspace, user).await?;
    let id = check_own(&app, &workspace, &id, MISSING).await?;
    const QUERY: &str = "DELETE FROM environment_knowledge WHERE environment_id = $1 AND filename = $2 RETURNING id";
    removed(app.db.one(QUERY, params![id, &name]).await?, MISSING)
}

pub async fn add_instruction(
    State(app): State<Shared>,
    User(user): User,
    Path((workspace, id)): Two,
    body: Json,
) -> Answer {
    let body = body.validated(&INSTRUCTION)?;
    check_member(&app, &workspace, user).await?;
    let id = check_own(&app, &workspace, &id, MISSING).await?;
    const QUERY: &str = "
        INSERT INTO environment_instructions (environment_id, filename, content) VALUES ($1, $2, $3) RETURNING *";
    let values = params![id, body["filename"].as_str(), body["content"].as_str()];
    answer(201, json!({ "data": app.db.one(QUERY, values).await? }))
}

const NO_INSTRUCTION: &str = "Instruction not found";

pub async fn update_instruction(
    State(app): State<Shared>,
    User(user): User,
    Path((workspace, id, instruction)): Three,
    body: Json,
) -> Answer {
    let body = body.validated(&UPDATE_INSTRUCTION)?;
    check_member(&app, &workspace, user).await?;
    let id = check_own(&app, &workspace, &id, NO_INSTRUCTION).await?;
    let Ok(instruction) = instruction.parse::<Uuid>() else { return fail(404, NO_INSTRUCTION) };
    const QUERY: &str = "
        UPDATE environment_instructions SET filename = coalesce($3, filename), content = coalesce($4, content)
        WHERE id = $1 AND environment_id = $2 RETURNING *";
    let values = params![instruction, id, body["filename"].as_str(), body["content"].as_str()];
    app.db.one(QUERY, values).await?.map_or_else(|| fail(404, NO_INSTRUCTION), data)
}

pub async fn remove_instruction(
    State(app): State<Shared>,
    User(user): User,
    Path((workspace, id, instruction)): Three,
) -> Answer {
    check_member(&app, &workspace, user).await?;
    let id = check_own(&app, &workspace, &id, NO_INSTRUCTION).await?;
    let Ok(instruction) = instruction.parse::<Uuid>() else { return fail(404, NO_INSTRUCTION) };
    const QUERY: &str = "DELETE FROM environment_instructions WHERE id = $1 AND environment_id = $2 RETURNING id";
    match app.db.one(QUERY, params![instruction, id]).await? {
        Some(_) => data(json!({ "id": instruction.to_string(), "deleted": true })),
        None => fail(404, NO_INSTRUCTION),
    }
}
