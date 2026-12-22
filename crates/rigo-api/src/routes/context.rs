//! What the AI is told about projects, workspaces and users.

use std::sync::LazyLock;

use axum::extract::{Path, State};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{check_project, edit_project, open_project};
use crate::{
    Shared,
    context::{Owner, changed, usual},
    http::{Answer, Failure, Json, User, answer, data, fail, refuse},
    limits::MAX_CONTEXT,
    zod::{Rule, Schema, is_uuid, object, text},
};

type One = Path<String>;
type Two = Path<(String, String)>;

const TOO_LONG: &str = "Content must be under 50,000 characters";
static UPDATE: LazyLock<Schema> =
    LazyLock::new(|| object([("content", text().rule(Rule::Max(50_000, Some(TOO_LONG))))]));
static CREATE: LazyLock<Schema> =
    LazyLock::new(|| object([("content", text().rule(Rule::Max(50_000, Some(TOO_LONG))).optional())]));

const MISSING: &str = "Context file not found";

/// What is wrong with a name.
fn problems(name: &str) -> Vec<&'static str> {
    let mut problems = Vec::new();
    if name.len() > 64 {
        problems.push("String must contain at most 64 character(s)");
    }
    let known = |c: char| matches!(c, 'a'..='z' | '0'..='9' | '.' | '_' | '-');
    let start = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    if !name.strip_suffix(".md").is_some_and(|name| name.starts_with(start) && name.chars().all(known)) {
        problems.push(
            "Filename must be lowercase, end with .md, and use only a-z, 0-9, dots, hyphens, underscores",
        );
    }
    problems
}

fn check_name(name: &str) -> Result<(), Failure> {
    if problems(name).is_empty() { Ok(()) } else { fail(400, "Invalid filename") }
}

fn check_name_in_detail(name: &str) -> Result<(), Failure> {
    let problems = problems(name);
    if problems.is_empty() {
        return Ok(());
    }
    refuse(
        400,
        json!({ "error": "Invalid filename", "details": { "formErrors": problems, "fieldErrors": {} } }),
    )
}

/// The files, and how much of what the AI can be told they are.
fn describe(files: Vec<Value>) -> Value {
    let size: usize =
        files.iter().map(|file| file["content"].as_str().unwrap_or_default().encode_utf16().count()).sum();
    let tokens = size.div_ceil(4);
    let stats = json!({
        "totalFiles": files.len(), "totalChars": size, "estimatedTokens": tokens,
        "budgetUsedPercent": (tokens * 100 + MAX_CONTEXT / 2) / MAX_CONTEXT,
    });
    json!({ "files": files, "stats": stats })
}

async fn complete(app: &Shared, project: &str, user: Uuid) -> Result<Value, Failure> {
    open_project(app, project, user).await?;
    Ok(describe(Owner::project(check_project(project)?).complete(app).await?))
}

pub async fn list(State(app): State<Shared>, User(user): User, Path(project): One) -> Answer {
    data(complete(&app, &project, user).await?)
}

pub async fn initialize(State(app): State<Shared>, User(user): User, Path(project): One) -> Answer {
    answer(201, json!({ "data": complete(&app, &project, user).await? }))
}

pub async fn read(State(app): State<Shared>, User(user): User, Path((project, name)): Two) -> Answer {
    open_project(&app, &project, user).await?;
    match Owner::project(check_project(&project)?).read(&app, &name).await? {
        Some(file) => data(file),
        None => fail(404, MISSING),
    }
}

pub async fn update(State(app): State<Shared>, User(user): User, Path((project, name)): Two, body: Json) -> Answer {
    let body = body.validated(&UPDATE)?;
    check_name_in_detail(&name)?;
    edit_project(&app, &project, user).await?;
    let project = check_project(&project)?;
    let file = Owner::project(project).write(&app, &name, body["content"].as_str().unwrap_or_default()).await?;
    changed(&app, project).await?;
    data(file)
}

pub async fn create(State(app): State<Shared>, User(user): User, Path((project, name)): Two, body: Json) -> Answer {
    let body = body.validated(&CREATE)?;
    check_name_in_detail(&name)?;
    edit_project(&app, &project, user).await?;
    let project = check_project(&project)?;
    let file = Owner::project(project).create(&app, &name, body["content"].as_str().unwrap_or_default()).await?;
    let Some(file) = file else { return fail(409, "Context file already exists. Use PUT to update.") };
    changed(&app, project).await?;
    answer(201, json!({ "data": file }))
}

/// Those that every project has become what they were.
pub async fn remove(State(app): State<Shared>, User(user): User, Path((project, name)): Two) -> Answer {
    check_name(&name)?;
    edit_project(&app, &project, user).await?;
    let project = check_project(&project)?;
    let owner = Owner::project(project);
    if let Some((_, content)) = usual().find(|(usual, _)| *usual == name) {
        owner.write(&app, &name, content).await?;
    } else if !owner.remove(&app, &name).await? {
        return fail(404, MISSING);
    }
    changed(&app, project).await?;
    data(json!({ "deleted": true }))
}

async fn check_role(app: &Shared, workspace: &str, user: Uuid, admin: bool) -> Result<(), Failure> {
    if !is_uuid(workspace) {
        return fail(400, "Invalid workspace id");
    }
    match app.db.member(workspace, user).await?.as_deref() {
        None => fail(403, "Not a member of this workspace"),
        Some("owner" | "admin") => Ok(()),
        Some(_) if admin => fail(403, "Requires admin role or higher"),
        Some(_) => Ok(()),
    }
}

pub async fn list_workspace(State(app): State<Shared>, User(user): User, Path(workspace): One) -> Answer {
    check_role(&app, &workspace, user, false).await?;
    data(describe(Owner::workspace(&workspace).files(&app).await?))
}

pub async fn read_workspace(State(app): State<Shared>, User(user): User, Path((workspace, name)): Two) -> Answer {
    check_role(&app, &workspace, user, false).await?;
    match Owner::workspace(&workspace).read(&app, &name).await? {
        Some(file) => data(file),
        None => fail(404, "Not found"),
    }
}

pub async fn update_workspace(
    State(app): State<Shared>,
    User(user): User,
    Path((workspace, name)): Two,
    body: Json,
) -> Answer {
    check_role(&app, &workspace, user, true).await?;
    let body = body.validated(&UPDATE)?;
    check_name(&name)?;
    data(Owner::workspace(&workspace).write(&app, &name, body["content"].as_str().unwrap_or_default()).await?)
}

pub async fn remove_workspace(State(app): State<Shared>, User(user): User, Path((workspace, name)): Two) -> Answer {
    check_role(&app, &workspace, user, true).await?;
    check_name(&name)?;
    if !Owner::workspace(&workspace).remove(&app, &name).await? {
        return fail(404, MISSING);
    }
    data(json!({ "deleted": true }))
}

pub async fn list_mine(State(app): State<Shared>, User(user): User, Path(workspace): One) -> Answer {
    check_role(&app, &workspace, user, false).await?;
    data(json!({ "files": Owner::user(user, &workspace).files(&app).await? }))
}

pub async fn update_mine(
    State(app): State<Shared>,
    User(user): User,
    Path((workspace, name)): Two,
    body: Json,
) -> Answer {
    check_role(&app, &workspace, user, false).await?;
    let body = body.validated(&UPDATE)?;
    check_name(&name)?;
    data(Owner::user(user, &workspace).write(&app, &name, body["content"].as_str().unwrap_or_default()).await?)
}
