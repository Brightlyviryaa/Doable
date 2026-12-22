//! What new projects can start as.

use std::{
    collections::{BTreeMap, HashMap},
    path::Path as Folder,
    sync::LazyLock,
};

use axum::{
    extract::{Path, Query, State},
    http::header,
    response::{Html, IntoResponse},
};
use chrono::Utc;
use serde_json::{Value, json};
use tokio::task::spawn_blocking;
use uuid::Uuid;

use super::{check_project, edit_project, frameworks, open_project, slug};
use crate::{
    Shared,
    context::{Owner, usual},
    db::json as as_json,
    files,
    git::Repository,
    http::{Answer, Failure, Json, User, answer, data, fail},
    params,
    templates::{self, Template},
    zod::{Schema, object, text, uuid},
};

type One = Path<String>;

static FILL: LazyLock<Schema> =
    LazyLock::new(|| object([("projectId", uuid()), ("projectName", text().min(1).max(128).optional())]));
static USE: LazyLock<Schema> =
    LazyLock::new(|| object([("projectName", text().min(1).max(128)), ("workspaceId", uuid())]));
static SAVE: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("projectId", uuid()),
        ("name", text().min(1).max(128)),
        ("description", text().max(500).optional()),
        ("category", text().max(50).optional()),
    ])
});

pub(super) fn find(id: &str) -> Result<Template, Failure> {
    templates::find(id).map_or_else(|| fail(404, "Template not found"), Ok)
}

fn describe(template: Template) -> Value {
    let text = |field| template.text(field);
    json!({
        "id": text("id"), "name": text("name"), "description": text("description"), "category": text("category"),
        "tags": template.tags(), "previewImageUrl": null, "isOfficial": true,
    })
}

/// Those for frameworks that new projects can use.
pub async fn list(
    State(app): State<Shared>,
    User(_): User,
    Query(query): Query<HashMap<String, String>>,
) -> Answer {
    let given = |name: &str| query.get(name).filter(|value| !value.is_empty());
    let category = given("category");
    let search = given("search").map(|search| search.to_lowercase());
    let frameworks = frameworks::enabled(&app).await?;
    let wanted = |template: &Template| {
        let tags = || template.tags().as_array().into_iter().flatten().filter_map(Value::as_str);
        let mut texts = [template.text("name"), template.text("description")].into_iter().chain(tags());
        frameworks.iter().any(|framework| framework == template.text("framework_id"))
            && category.is_none_or(|category| category == template.text("category"))
            && search.as_ref().is_none_or(|search| texts.any(|text| text.to_lowercase().contains(search)))
    };
    let found: Vec<_> = templates::all()
        .filter(wanted)
        .map(|template| {
            let mut described = describe(template);
            described["fileCount"] = template.files().len().into();
            described
        })
        .collect();
    let mut categories: Vec<_> = templates::all().map(|template| template.text("category")).collect();
    categories.sort_unstable();
    categories.dedup();
    data(json!({ "templates": found, "categories": categories }))
}

pub async fn read(User(_): User, Path(id): One) -> Answer {
    let template = find(&id)?;
    let mut described = describe(template);
    let files = template.files();
    described["files"] = files.keys().copied().collect();
    described["codeFiles"] = json!(files);
    described["hasContextOverrides"] = (!template.context().is_empty()).into();
    data(described)
}

/// For anybody: it is shown in a frame, which cannot say who is asking.
pub async fn preview(Path(id): One) -> Answer {
    let page = find(&id)?.preview();
    Ok(([(header::CACHE_CONTROL, "public, max-age=300")], Html(page)).into_response())
}

/// The files of a template for a project with this name.
pub(super) fn files_for(template: Template, name: Option<&str>) -> BTreeMap<String, String> {
    let named = |content: &str| match name {
        Some(name) => content.replace("doable-project", &slug(name)),
        None => content.to_owned(),
    };
    template.files().into_iter().map(|(file, content)| (file.to_owned(), named(content))).collect()
}

/// Tells the AI about the project, also in files that people see.
async fn explain(app: &Shared, project: Uuid, template: Template, files: Vec<String>) -> Result<Value, Failure> {
    let owner = Owner::project(project);
    owner.complete(app).await?;
    let own = template.context();
    for (name, content) in &own {
        owner.write(app, name, content).await?;
    }
    let mut shown: BTreeMap<_, _> = usual().collect();
    shown.extend(own);
    let shown = shown.into_iter().map(|(name, content)| (format!(".doable/{name}"), content.to_owned()));
    save(app, project, &shown.collect()).await?;
    let known = owner.files(app).await?;
    Ok(json!({
        "projectId": project.to_string(), "templateId": template.text("id"), "filesCreated": files,
        "contextFilesCreated": known.iter().map(|file| &file["filename"]).collect::<Vec<_>>(),
    }))
}

async fn save(app: &Shared, project: Uuid, files: &BTreeMap<String, String>) -> Result<(), Failure> {
    const QUERY: &str = "
        INSERT INTO project_files (project_id, file_path, content)
        SELECT $1, key, value FROM jsonb_each_text($2::jsonb)
        ON CONFLICT (project_id, file_path) DO UPDATE SET content = excluded.content, updated_at = now()";
    app.db.all(QUERY, params![project, as_json(&json!(files))]).await?;
    Ok(())
}

pub async fn fill(State(app): State<Shared>, User(user): User, Path(id): One, body: Json) -> Answer {
    let body = body.validated(&FILL)?;
    let template = find(&id)?;
    let project = body["projectId"].as_str().unwrap_or_default();
    edit_project(&app, project, user).await?;
    let project = check_project(project)?;
    let files = files_for(template, body["projectName"].as_str());
    save(&app, project, &files).await?;
    let result = explain(&app, project, template, files.into_keys().collect()).await?;
    answer(201, json!({ "data": result }))
}

/// Writes the files of a new project, and `package.json` last: with it, a
/// project counts as whole.
pub(super) fn write(folder: &Folder, files: &BTreeMap<String, String>) -> Result<(), String> {
    std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
    let last = |name: &str| name == "package.json";
    for (name, content) in files.iter().filter(|(name, _)| !last(name)).chain(files.iter().filter(|(name, _)| last(name))) {
        files::write(folder, name, content)?;
    }
    Ok(())
}

/// Makes a project from a template. What it needs is installed when it is
/// opened.
pub async fn start(State(app): State<Shared>, User(user): User, Path(id): One, body: Json) -> Answer {
    let body = body.validated(&USE)?;
    let template = find(&id)?;
    let workspace = body["workspaceId"].as_str().unwrap_or_default();
    if app.db.member(workspace, user).await?.is_none_or(|role| role == "viewer") {
        return fail(403, "Access denied — requires member role or higher");
    }
    let name = body["projectName"].as_str().unwrap_or_default();
    let files = files_for(template, Some(name));
    let project = Uuid::new_v4();
    let slug = format!("{}-{:x}", slug(name), Utc::now().timestamp_millis());
    const CREATE: &str = "
        INSERT INTO projects (id, name, slug, description, workspace_id, framework_id)
        VALUES ($1, $2, $3, $4, $5, $6)";
    let (description, framework) = (template.text("description"), template.text("framework_id"));
    app.db.all(CREATE, params![project, name, &slug, description, workspace, framework]).await?;
    save(&app, project, &files).await?;

    let folder = app.projects.join(project.to_string());
    let names = files.keys().cloned().collect();
    let written = {
        let folder = folder.clone();
        spawn_blocking(move || write(&folder, &files)).await?
    };
    // Otherwise they are written when it is opened, from the database.
    match written {
        Ok(()) => {
            if let Err(error) = Repository::create(&folder).await {
                tracing::warn!("project {project} has no history: {error}");
            }
        }
        Err(error) => tracing::warn!("cannot write the files of project {project}: {error}"),
    }
    answer(201, json!({ "data": explain(&app, project, template, names).await? }))
}

/// Keeps the files of a project as a template, without secrets.
pub async fn keep(State(app): State<Shared>, User(user): User, body: Json) -> Answer {
    let body = body.validated(&SAVE)?;
    let project = body["projectId"].as_str().unwrap_or_default();
    open_project(&app, project, user).await?;
    const PLAN: &str = "
        SELECT w.id FROM projects p JOIN workspaces w ON w.id = p.workspace_id
        WHERE p.id = $1 AND w.plan IN ('business', 'enterprise')";
    if app.db.one(PLAN, params![project]).await?.is_none() {
        return fail(403, "Saving as template requires a Business or Enterprise plan");
    }
    const QUERY: &str = "
        WITH files AS (
          SELECT coalesce(jsonb_object_agg(file_path, content), '{}') AS files, count(*)::int AS count
          FROM project_files
          WHERE project_id = $1 AND file_path NOT LIKE '.doable/%'
            AND (file_path !~ '(^|/)\\.env[^/]*$' OR file_path ~ '\\.example$')
        )
        INSERT INTO templates (name, description, category, code_files, is_official, created_by)
        SELECT $2, $3, $4, files, false, $5 FROM files
        RETURNING id, (SELECT count FROM files) AS count";
    let name = body["name"].as_str();
    let values = params![project, name, body["description"].as_str(), body["category"].as_str(), user];
    let saved = app.db.one(QUERY, values).await?.unwrap_or_default();
    let saved = json!({ "templateId": saved["id"], "name": name, "fileCount": saved["count"] });
    answer(201, json!({ "data": saved }))
}
