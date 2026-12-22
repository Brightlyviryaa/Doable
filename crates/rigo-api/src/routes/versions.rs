//! Earlier versions of projects. Those with a git repository have its commits,
//! others have snapshots in the database.

use std::{
    cmp::Ordering,
    collections::{BTreeMap, HashMap},
    path::{Path as Folder, PathBuf},
    sync::LazyLock,
};

use axum::extract::{Path, Query, State};
use chrono::Utc;
use serde_json::{Value, json};
use tokio::{sync::Semaphore, task::spawn_blocking};
use uuid::Uuid;

use super::{edit_project, open_project, whole_number};
use crate::{
    App, Shared, activity,
    db::{is_duplicate, iso, json as as_json},
    files::{self, Files, is_secret},
    git::{self, Commit, Repository, is_sha, summary},
    http::{Answer, Failure, Json, User, answer, data, fail},
    limits::{MAX_COMPARED, MAX_READERS, MAX_SNAPSHOT, MAX_SNAPSHOT_FILE, MAX_SNAPSHOT_FILES},
    params,
    providers::compare as by_name,
    zod::{Schema, is_uuid, object, text},
};

type One = Path<String>;
type Two = Path<(String, String)>;

/// Whole projects take memory, so only a few are held at once.
static READERS: Semaphore = Semaphore::const_new(MAX_READERS);

/// Without the snapshot, which can be large.
macro_rules! row {
    () => {
        "id, project_id, version_number, description, bookmarked, created_by, created_at, commit_sha"
    };
}

/// The folder of a project, once it has files.
fn folder(app: &App, project: &str) -> Option<PathBuf> {
    Some(app.projects.join(project.to_lowercase())).filter(|folder| folder.join("package.json").exists())
}

fn no_version<T>() -> Result<T, Failure> {
    fail(404, "Version not found")
}

fn describe(commit: &Commit, number: i64, bookmarked: bool) -> Value {
    let mut version = json!({
        "id": commit.sha, "project_id": "", "version_number": number, "description": commit.message,
        "bookmarked": bookmarked, "created_by": commit.author, "created_at": commit.time,
        "sha": commit.sha, "shortSha": commit.short,
        "filesChanged": commit.files, "insertions": commit.added, "deletions": commit.removed,
    });
    if let Some(kind) = &commit.kind {
        version["type"] = kind.as_str().into();
    }
    version
}

pub async fn list(
    State(app): State<Shared>,
    User(user): User,
    Path(project): One,
    Query(query): Query<HashMap<String, String>>,
) -> Answer {
    open_project(&app, &project, user).await?;
    let number = |name: &str| query.get(name).and_then(|text| whole_number(text)).filter(|number| *number != 0);
    let page = number("page").unwrap_or(1).clamp(1, 1_000_000);
    let size = number("pageSize").unwrap_or(20).clamp(1, 100);
    let skip = (page - 1) * size;

    let folder = folder(&app, &project);
    let (total, versions) = if let Some(git) = folder.as_deref().and_then(Repository::open) {
        let (total, commits) = tokio::try_join!(git.count("HEAD"), git.log(size, skip))?;
        const QUERY: &str = "SELECT commit_sha FROM version_bookmarks WHERE project_id = $1 AND commit_sha = ANY($2::text[])";
        let shas: Vec<_> = commits.iter().map(|commit| commit.sha.as_str()).collect();
        let kept = app.db.all(QUERY, params![&project, crate::db::array(&shas)]).await?;
        let kept = |commit: &Commit| kept.iter().any(|row| row["commit_sha"] == commit.sha.as_str());
        let versions = commits.iter().zip(0..).map(|(commit, index)| describe(commit, total - skip - index, kept(commit)));
        (total, versions.collect())
    } else {
        const COUNT: &str = "SELECT count(*)::int AS total FROM project_versions WHERE project_id = $1";
        const QUERY: &str = "
            SELECT id, project_id, version_number, description, bookmarked, created_by, created_at FROM project_versions
            WHERE project_id = $1 ORDER BY version_number DESC LIMIT $2 OFFSET $3";
        let total = app.db.one(COUNT, params![&project]).await?.and_then(|row| row["total"].as_i64()).unwrap_or(0);
        (total, app.db.all(QUERY, params![&project, size, skip]).await?)
    };
    let pages = (total as u64).div_ceil(size as u64);
    let pagination = json!({ "total": total, "page": page, "pageSize": size, "totalPages": pages });
    answer(200, json!({ "data": versions, "pagination": pagination }))
}

pub async fn read(State(app): State<Shared>, User(user): User, Path((project, id)): Two) -> Answer {
    open_project(&app, &project, user).await?;
    if is_sha(&id) {
        let folder = folder(&app, &project);
        let Some(git) = folder.as_deref().and_then(Repository::open) else { return no_version() };
        let Some(commit) = git.find(&id).await? else { return no_version() };
        const QUERY: &str = "SELECT 1 AS kept FROM version_bookmarks WHERE project_id = $1 AND commit_sha = $2";
        let kept = app.db.one(QUERY, params![&project, &commit.sha]).await?.is_some();
        let number = git.count(&commit.sha).await?;
        return data(describe(&commit, number, kept));
    }
    let _permit = READERS.acquire().await?;
    data(find(&app, &project, &id).await?)
}

/// A version with its snapshot, without the secrets that were once kept there.
async fn find(app: &App, project: &str, id: &str) -> Result<Value, Failure> {
    const QUERY: &str = "SELECT * FROM project_versions WHERE id = $1 AND project_id = $2";
    if !is_uuid(id) {
        return no_version();
    }
    let Some(mut version) = app.db.one(QUERY, params![id, project]).await? else { return no_version() };
    if let Some(files) = version["snapshot_data"]["files"].as_array_mut() {
        files.retain(|file| file["path"].as_str().is_some_and(|path| !is_secret(path)));
    }
    Ok(version)
}

fn is_left_out(folder: &str) -> bool {
    folder.starts_with('.') || matches!(folder, "node_modules" | "dist" | "__pycache__")
}

/// What is text, except secrets and what is made from the rest.
fn snapshot(root: &Folder) -> Result<Value, &'static str> {
    let mut files = Vec::new();
    let mut size = 0;
    for file in Files::of(root, is_left_out) {
        if file.size > MAX_SNAPSHOT_FILE || file.name.ends_with(".lock") || is_secret(&file.name) {
            continue;
        }
        let Some(content) = files::read(&file.path) else { continue };
        size += content.len();
        if files.len() == MAX_SNAPSHOT_FILES || size > MAX_SNAPSHOT {
            return Err("Project is too large for a snapshot");
        }
        files.push(json!({ "path": file.name, "size": content.len(), "content": content }));
    }
    Ok(json!({ "files": files, "createdAt": iso(Utc::now()), "totalSize": size }))
}

async fn save(app: &App, project: &str, root: PathBuf, user: Uuid, description: Option<&str>) -> Result<Value, Failure> {
    let snapshot = match spawn_blocking(move || snapshot(&root)).await? {
        Ok(snapshot) => as_json(&snapshot),
        Err(reason) => return fail(413, reason),
    };
    const QUERY: &str = concat!(
        "INSERT INTO project_versions (project_id, version_number, description, created_by, snapshot_data)
         SELECT $1, coalesce(max(version_number), 0) + 1, $2, $3, $4::jsonb FROM project_versions WHERE project_id = $1
         RETURNING ",
        row!()
    );
    let params = [project.into(), description.into(), user.into(), snapshot];
    let mut saved = app.db.one(QUERY, &params).await;
    // Node takes snapshots too, and may have used the number.
    for _ in 0..3 {
        if saved.as_ref().is_err_and(is_duplicate) {
            saved = app.db.one(QUERY, &params).await;
        }
    }
    saved?.ok_or_else(|| Failure::Internal("a version was not saved".into()))
}

static CREATE: LazyLock<Schema> = LazyLock::new(|| object([("description", text().max(2000).nullish())]));

async fn create_as(app: Shared, user: Uuid, project: String, body: Json, name: impl Fn(Option<&str>) -> Option<String>) -> Answer {
    edit_project(&app, &project, user).await?;
    // It can be left out.
    let body = body.value().ok().filter(Value::is_object).unwrap_or_else(|| json!({}));
    let Ok(body) = CREATE.parse(&body) else { return fail(400, "Invalid description") };
    let Some(root) = folder(&app, &project) else { return fail(400, "Project not scaffolded") };
    let _permit = READERS.acquire().await?;
    let version = save(&app, &project, root, user, name(body["description"].as_str()).as_deref()).await?;
    activity::record(&app, &project, user, "version_create", "created a version snapshot").await?;
    answer(201, json!({ "data": version }))
}

pub async fn create(State(app): State<Shared>, User(user): User, Path(project): One, body: Json) -> Answer {
    create_as(app, user, project, body, |text| text.map(str::to_owned)).await
}

pub async fn create_auto(State(app): State<Shared>, User(user): User, Path(project): One, body: Json) -> Answer {
    create_as(app, user, project, body, |text| Some(format!("[Auto] {}", text.unwrap_or("AI-generated changes")))).await
}

/// Takes back what the AI changed for a message, and everything after it.
pub async fn undo(State(app): State<Shared>, User(user): User, Path(project): One, body: Json) -> Answer {
    edit_project(&app, &project, user).await?;
    let body = body.value()?;
    let Some(message) = body["messageId"].as_str().filter(|id| !id.trim().is_empty() && !id.contains('\0')) else {
        return fail(400, "Missing required field: messageId");
    };
    let Some(root) = folder(&app, &project) else { return fail(400, "Project not scaffolded") };
    let Some(git) = Repository::open(&root) else { return fail(400, "Project does not have git history") };
    let _changing = git::change(&project).await;
    let nothing = "No version found for this message";
    let Some(commit) = git.caused_by(message).await? else { return fail(404, nothing) };
    let Some(before) = git.find(&format!("{}~1", commit.sha)).await? else { return fail(404, nothing) };
    let new = git.restore(before).await?;
    data(json!({ "undone": true, "revertedCommit": commit.sha, "newCommit": new.sha }))
}

pub async fn restore(State(app): State<Shared>, User(user): User, Path((project, id)): Two) -> Answer {
    edit_project(&app, &project, user).await?;
    let Some(root) = folder(&app, &project) else { return fail(400, "Project not scaffolded") };
    let _changing = git::change(&project).await;
    if is_sha(&id) {
        let Some(git) = Repository::open(&root) else { return no_version() };
        let Some(old) = git.find(&id).await? else { return no_version() };
        let new = git.restore(old).await?;
        let restored = json!({ "id": new.sha, "message": new.message, "sha": new.sha, "restored": true });
        return answer(201, json!({ "data": restored }));
    }

    let _permit = READERS.acquire().await?;
    let version = find(&app, &project, &id).await?;
    let number = version["version_number"].clone();
    let folder = root.clone();
    let restored = spawn_blocking(move || {
        let files = version["snapshot_data"]["files"].as_array()?;
        let mut restored = 0;
        for file in files {
            let (Some(name), Some(content)) = (file["path"].as_str(), file["content"].as_str()) else { continue };
            match files::write(&folder, name, content) {
                Ok(()) => restored += 1,
                Err(error) => tracing::warn!("cannot restore {name}: {error}"),
            }
        }
        Some(restored)
    });
    let Some(restored) = restored.await? else { return fail(404, "Version has no snapshot") };
    let description = format!("Restored from v{number} ({restored} files)");
    answer(201, json!({ "data": save(&app, &project, root, user, Some(&description)).await? }))
}

pub async fn bookmark(State(app): State<Shared>, User(user): User, Path((project, id)): Two, body: Json) -> Answer {
    edit_project(&app, &project, user).await?;
    let Some(kept) = body.value()?["bookmarked"].as_bool() else {
        return fail(400, "Missing required field: bookmarked (boolean)");
    };
    if is_sha(&id) {
        let folder = folder(&app, &project);
        let Some(git) = folder.as_deref().and_then(Repository::open) else { return no_version() };
        // Lists have whole ids.
        let Some(sha) = git.resolve(&id).await else { return no_version() };
        let query = if kept {
            "INSERT INTO version_bookmarks (project_id, commit_sha) VALUES ($1, $2) ON CONFLICT DO NOTHING"
        } else {
            "DELETE FROM version_bookmarks WHERE project_id = $1 AND commit_sha = $2"
        };
        app.db.all(query, params![&project, &sha]).await?;
        return data(json!({ "id": sha, "bookmarked": kept }));
    }
    const QUERY: &str = concat!(
        "UPDATE project_versions SET bookmarked = $3 WHERE id = $1 AND project_id = $2 RETURNING ",
        row!()
    );
    let version = if is_uuid(&id) { app.db.one(QUERY, params![&id, &project, kept]).await? } else { None };
    version.map_or_else(no_version, data)
}

pub async fn compare(
    State(app): State<Shared>,
    User(user): User,
    Path((project, old, new)): Path<(String, String, String)>,
) -> Answer {
    open_project(&app, &project, user).await?;
    let _permit = READERS.acquire().await?;
    if is_sha(&old) && is_sha(&new) {
        let folder = folder(&app, &project);
        let Some(git) = folder.as_deref().and_then(Repository::open) else { return no_version() };
        let (Some(old), Some(new)) = tokio::join!(git.resolve(&old), git.resolve(&new)) else { return no_version() };
        return data(git.compare(&old, &new).await?);
    }
    let old = find(&app, &project, &old).await?;
    let new = find(&app, &project, &new).await?;
    data(spawn_blocking(move || differences(&old["snapshot_data"], &new["snapshot_data"])).await?)
}

fn differences(old: &Value, new: &Value) -> Value {
    let files = |snapshot: &'_ Value| -> BTreeMap<String, Value> {
        let files = snapshot["files"].as_array().into_iter().flatten();
        files.filter_map(|file| Some((file["path"].as_str()?.to_owned(), file.clone()))).collect()
    };
    let (mut old, new) = (files(old), files(new));
    let mut changes = Vec::new();
    for (path, new) in new {
        match old.remove(&path) {
            Some(old) if old["content"] == new["content"] => {}
            Some(old) => changes.push((1, path, Some(old), Some(new))),
            None => changes.push((2, path, None, Some(new))),
        }
    }
    changes.extend(old.into_iter().map(|(path, old)| (0, path, Some(old), None)));
    changes.sort_by(|a, b| match a.0.cmp(&b.0) {
        Ordering::Equal => by_name(&a.1, &b.1),
        order => order,
    });

    let mut left = MAX_COMPARED;
    let changes = changes.into_iter().map(|(kind, path, old, new)| {
        let kind = ["deleted", "modified", "added"][kind];
        let mut change = json!({ "path": path, "type": kind });
        for (file, content, size) in [(old, "oldContent", "oldSize"), (new, "newContent", "newSize")] {
            let Some(mut file) = file else { continue };
            change[size] = file["size"].take();
            let length = file["content"].as_str().map_or(0, str::len);
            if length <= left {
                left -= length;
                change[content] = file["content"].take();
            }
        }
        change
    });
    summary(changes.collect())
}
