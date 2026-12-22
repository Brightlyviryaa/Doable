//! Projects their owners show to everybody, and copies made of them.

use std::{collections::HashMap, path::Path as Folder, sync::LazyLock};

use axum::{
    extract::{Path, Query, State},
    response::{IntoResponse, Redirect},
};
use chrono::Utc;
use deadpool_postgres::Transaction;
use serde_json::{Value, json};
use tokio::{fs, time::timeout};
use tokio_postgres::types::ToSql;
use uuid::Uuid;

use super::whole_number;
use crate::{
    Shared,
    db::Param,
    http::{Answer, Failure, Json, PlatformAdmin, User, answer, data, fail, refuse},
    limits::{MAX_REMIX, MAX_REMIX_FILE, MAX_REMIX_FILES, REMIX_TIMEOUT},
    params,
    zod::{Bool, Rule, Schema, is_uuid, object, text},
};

type One = Path<String>;

static SHARE: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("title", text().min(1).max(200)),
        ("description", text().max(1000).optional()),
        ("category", text().max(50).optional()),
        ("thumbnailUrl", text().rule(Rule::Url).optional()),
    ])
});
static REMIX: LazyLock<Schema> = LazyLock::new(|| object([("projectName", text().min(1).max(128).optional())]));
static FEATURE: LazyLock<Schema> = LazyLock::new(|| object([("featured", Bool)]));

pub async fn discover(State(app): State<Shared>, Query(asked): Query<HashMap<String, String>>) -> Answer {
    macro_rules! matching {
        () => {
            " FROM public_projects WHERE ($1::text IS NULL OR category = $1)
               AND ($2::text IS NULL OR title ILIKE $2 OR description ILIKE $2)"
        };
    }
    const TOTAL: &str = concat!("SELECT count(*)::int AS total", matching!());
    const PAGE: &str = concat!("SELECT *", matching!(), " ORDER BY published_at DESC, id LIMIT $3 OFFSET $4");
    let given = |name: &str| asked.get(name).map(String::as_str).filter(|value| !value.is_empty());
    let number = |name: &str, usual: i64| {
        given(name).and_then(whole_number).filter(|number| *number != 0).unwrap_or(usual).clamp(1, i32::MAX.into())
    };
    let (page, size) = (number("page", 1), number("pageSize", 20).min(50));
    let (category, search) = (given("category"), given("search").map(|text| format!("%{text}%")));
    let total = app.db.one(TOTAL, params![category, search.as_ref()]).await?.unwrap_or_default();
    let projects = app.db.all(PAGE, params![category, search.as_ref(), size, (page - 1) * size]).await?;
    data(json!({ "projects": projects, "total": total["total"], "page": page, "pageSize": size }))
}

pub async fn featured(State(app): State<Shared>) -> Answer {
    const QUERY: &str = "
        SELECT shown.*, u.display_name AS shared_by_name, u.avatar_url AS shared_by_avatar
        FROM public_projects shown LEFT JOIN users u ON u.id = shown.shared_by
        WHERE featured ORDER BY view_count DESC, remix_count DESC, shown.id LIMIT 12";
    data(json!({ "projects": app.db.all(QUERY, &[]).await? }))
}

fn column(rows: Vec<Value>, name: &str) -> Value {
    rows.into_iter().map(|mut row| row[name].take()).collect()
}

pub async fn categories(State(app): State<Shared>) -> Answer {
    const QUERY: &str = "SELECT DISTINCT category FROM public_projects WHERE category IS NOT NULL ORDER BY category";
    data(json!({ "categories": column(app.db.all(QUERY, &[]).await?, "category") }))
}

/// Checks that the user may show the project to others, which viewers may not.
async fn check_editor(app: &Shared, project: &str, user: Uuid) -> Result<(), Failure> {
    const QUERY: &str = "
        SELECT p.id FROM projects p JOIN workspace_members m ON m.workspace_id = p.workspace_id
        WHERE p.id = $1 AND m.user_id = $2 AND m.role <> 'viewer' AND p.deleted_at IS NULL";
    if is_uuid(project) && app.db.one(QUERY, params![project, user]).await?.is_some() {
        return Ok(());
    }
    fail(404, "Project not found or access denied")
}

pub async fn share(State(app): State<Shared>, User(user): User, Path(project): One, body: Json) -> Answer {
    let body = body.validated(&SHARE)?;
    check_editor(&app, &project, user).await?;
    const QUERY: &str = "
        INSERT INTO public_projects (project_id, title, description, category, thumbnail_url, shared_by, updated_at)
        VALUES ($1, $2, $3, $4, $5, $6, now())
        ON CONFLICT (project_id) DO UPDATE SET
          title = excluded.title, description = excluded.description, category = excluded.category,
          thumbnail_url = excluded.thumbnail_url,
          shared_by = coalesce(public_projects.shared_by, excluded.shared_by), updated_at = now()
        RETURNING *";
    let field = |name: &str| body[name].as_str();
    let values =
        params![&project, field("title"), field("description"), field("category"), field("thumbnailUrl"), user];
    answer(201, json!({ "data": app.db.one(QUERY, values).await? }))
}

pub async fn unshare(State(app): State<Shared>, User(user): User, Path(project): One) -> Answer {
    check_editor(&app, &project, user).await?;
    app.db.all("DELETE FROM public_projects WHERE project_id = $1", params![&project]).await?;
    data(json!({ "success": true }))
}

pub async fn renamed(User(_): User, Path(project): One) -> Answer {
    // Anything else has no place in an address.
    if !is_uuid(&project) {
        return fail(404, "Project not found or access denied");
    }
    Ok(Redirect::permanent(&format!("/community/{project}/share")).into_response())
}

pub async fn shared(State(app): State<Shared>, User(user): User) -> Answer {
    const QUERY: &str = "
        SELECT shown.project_id FROM public_projects shown
        JOIN projects p ON p.id = shown.project_id JOIN workspace_members m ON m.workspace_id = p.workspace_id
        WHERE m.user_id = $1 ORDER BY shown.published_at DESC";
    data(json!({ "projectIds": column(app.db.all(QUERY, params![user]).await?, "project_id") }))
}

pub async fn feature(
    State(app): State<Shared>,
    PlatformAdmin(_): PlatformAdmin,
    Path(project): One,
    body: Json,
) -> Answer {
    let body = body.validated(&FEATURE)?;
    const QUERY: &str = "
        UPDATE public_projects SET
          featured = $2, featured_at = CASE WHEN $2 THEN coalesce(featured_at, now()) END, updated_at = now()
        WHERE project_id = $1 RETURNING *";
    let project = Some(project).filter(|project| is_uuid(project));
    match app.db.one(QUERY, params![project, body["featured"].as_bool()]).await? {
        Some(project) => data(project),
        None => fail(404, "Public project not found"),
    }
}

fn slug(name: &str) -> String {
    let name = name.to_lowercase().replace(|c: char| !matches!(c, 'a'..='z' | '0'..='9'), "-");
    let mut name = name.split('-').filter(|part| !part.is_empty()).collect::<Vec<_>>().join("-");
    name.truncate(50);
    if name.is_empty() { "project".into() } else { name }
}

/// Copies a project that is shown to everybody into the user's first workspace
/// where they can edit.
pub async fn remix(State(app): State<Shared>, User(user): User, Path(source): One, body: Json) -> Answer {
    let body = body.validated(&REMIX)?;
    const SOURCE: &str = "
        SELECT title, shown.description FROM public_projects shown JOIN projects p ON p.id = shown.project_id
        WHERE p.id = $1 AND p.deleted_at IS NULL";
    let id = source.parse::<Uuid>().ok();
    let (Some(id), Some(original)) = (id, app.db.one(SOURCE, params![id]).await?) else {
        return fail(404, "Project not found or not public");
    };
    const WORKSPACE: &str = "
        SELECT workspace_id FROM workspace_members WHERE user_id = $1 AND role <> 'viewer' ORDER BY joined_at LIMIT 1";
    let Some(workspace) = app.db.one(WORKSPACE, params![user]).await? else {
        return fail(400, "No workspace found");
    };
    let workspace = workspace["workspace_id"].as_str();
    let title = original["title"].as_str().unwrap_or_default();
    let name = body["projectName"].as_str().map_or_else(|| format!("Remix of {title}"), str::to_owned);
    let mut slug = slug(&name);
    const TAKEN: &str = "SELECT id FROM projects WHERE workspace_id = $1 AND slug = $2";
    if app.db.one(TAKEN, params![workspace, &slug]).await?.is_some() {
        slug.truncate(38);
        slug = format!("{slug}-{:x}", Utc::now().timestamp_millis());
    }

    let work = async {
        let mut client = app.db.pool().get().await?;
        // Undone unless it gets to the end.
        let work = client.transaction().await?;
        let copy = Uuid::new_v4();
        const CREATE: &str =
            "INSERT INTO projects (id, name, slug, description, workspace_id) VALUES ($1, $2, $3, $4, $5)";
        let description = original["description"].as_str();
        execute(&work, CREATE, params![copy, &name, &slug, description, workspace]).await?;
        let files = copy_files(&work, &app.projects.join(id.to_string()), id, copy).await?;
        if files == 0 {
            return refuse(
                400,
                json!({
                    "error": "Source project has no files to remix. It may be an empty draft.",
                    "code": "SOURCE_HAS_NO_FILES",
                }),
            );
        }
        const RECORD: &str = "
            WITH remix AS (
              INSERT INTO project_remixes (source_project_id, forked_project_id, forked_by) VALUES ($1, $2, $3)
            )
            UPDATE public_projects SET remix_count = remix_count + 1 WHERE project_id = $1";
        execute(&work, RECORD, params![id, copy, user]).await?;
        work.commit().await?;
        let copied = json!({
            "projectId": copy.to_string(), "sourceProjectId": source, "name": name, "filesCopied": files,
        });
        answer(201, json!({ "data": copied }))
    };
    timeout(REMIX_TIMEOUT, work).await?
}

async fn execute(work: &Transaction<'_>, query: &str, values: &[Param]) -> Result<u64, tokio_postgres::Error> {
    let statement = work.prepare_cached(query).await?;
    let values: Vec<_> = values.iter().map(|value| value as &(dyn ToSql + Sync)).collect();
    work.execute(&statement, &values).await
}

/// Folders with what can be made again, or belongs to one copy.
const IGNORED: [&str; 14] = [
    "node_modules", ".git", "dist", ".next", ".turbo", ".vite", ".cache", ".parcel-cache", ".svelte-kit",
    "__pycache__", ".venv", "venv", "coverage", ".nyc_output",
];

/// What is on disk, or in the database for a project that was never opened.
/// Without secrets, and what is not text. Only one file is in memory at a time.
async fn copy_files(work: &Transaction<'_>, root: &Folder, source: Uuid, copy: Uuid) -> Result<u64, Failure> {
    if !fs::metadata(root).await.is_ok_and(|root| root.is_dir()) {
        const QUERY: &str = "
            INSERT INTO project_files (project_id, file_path, content)
            SELECT $2, file_path, content FROM project_files
            WHERE project_id = $1 AND (file_path !~ '(^|/)\\.env[^/]*$' OR file_path ~ '\\.example$')";
        return Ok(execute(work, QUERY, params![source, copy]).await?);
    }
    const SAVE: &str = "INSERT INTO project_files (project_id, file_path, content) VALUES ($1, $2, $3)";
    let (mut files, mut size) = (0, 0);
    let mut folders = vec![root.to_owned()];
    while let Some(folder) = folders.pop() {
        let Ok(mut entries) = fs::read_dir(&folder).await else { continue };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let (path, name) = (entry.path(), entry.file_name());
            let (Some(name), Ok(kind)) = (name.to_str(), entry.file_type().await) else { continue };
            if kind.is_dir() && !IGNORED.contains(&name) {
                folders.push(path);
                continue;
            }
            let secret = name.starts_with(".env") && !name.ends_with(".example");
            // Links are not files here, so nothing outside is copied.
            if !kind.is_file() || secret || !entry.metadata().await.is_ok_and(|file| file.len() <= MAX_REMIX_FILE) {
                continue;
            }
            let Some(relative) = path.strip_prefix(root).ok().and_then(Folder::to_str) else { continue };
            let Ok(Ok(content)) = fs::read(&path).await.map(String::from_utf8) else { continue };
            if content.contains('\0') {
                continue;
            }
            files += 1;
            size += content.len();
            if files > MAX_REMIX_FILES || size > MAX_REMIX {
                return fail(413, "Project is too large to remix");
            }
            execute(work, SAVE, params![copy, relative, content]).await?;
        }
    }
    Ok(files as u64)
}

#[cfg(test)]
mod tests {
    use super::slug;

    #[test]
    fn slugs() {
        assert_eq!(slug("Remix of  Toko Ani!"), "remix-of-toko-ani");
        assert_eq!(slug("日本"), "project");
        assert_eq!(slug(&"a".repeat(60)).len(), 50);
    }
}
