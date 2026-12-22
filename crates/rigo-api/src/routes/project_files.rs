//! The files of a project, for the editor.

use std::{
    fs::{self, File},
    io::{self, Seek},
    path::{Path as Folder, PathBuf},
    sync::LazyLock,
};

use axum::{
    body::Body,
    extract::{Path, State},
    http::header,
    response::IntoResponse,
};
use chrono::Utc;
use serde_json::json;
use tokio::{sync::Semaphore, task::spawn_blocking};
use tokio_util::io::ReaderStream;
use uuid::Uuid;
use zip::{ZipWriter, write::SimpleFileOptions};

use super::projects::{Found, find};
use crate::{
    Shared, activity,
    db::iso,
    files::{self, Files},
    http::{Answer, Failure, Json, User, answer, data, fail, refuse},
    limits::{MAX_BODY, MAX_CHANGES, MAX_DOWNLOAD, MAX_DOWNLOADS, MAX_FILE, MAX_FILE_BODY, MAX_LISTED},
    params,
    visual::{self, Change},
    zod::{Schema, object, text},
};

type One = Path<(String, String)>;

static CREATE: LazyLock<Schema> = LazyLock::new(|| object([("path", text().min(1)), ("content", text().default(""))]));

/// Folders and files that the editor leaves alone.
const HIDDEN: [&str; 3] = ["node_modules", ".git", "dist"];

fn is_hidden(name: &str) -> bool {
    HIDDEN.contains(&name) || (name.starts_with('.') && name != ".doable")
}

/// What the editor shows. This waits for the disk.
pub(crate) fn shown(root: &Folder) -> impl Iterator<Item = files::File> {
    Files::of(root, is_hidden).filter(|file| !file.name.rsplit('/').next().is_some_and(is_hidden)).take(MAX_LISTED)
}

/// The name of a file as the original kept it, if the editor may have it.
fn checked(name: &str) -> Result<String, Failure> {
    let wrong = |message: &str| refuse(400, json!({ "error": "invalid_path", "message": message }));
    let drive = matches!(name.as_bytes(), [letter, b':', b'/' | b'\\', ..] if letter.is_ascii_alphabetic());
    if name.is_empty() {
        return wrong("path is required and must be a non-empty string");
    } else if name.contains('\0') {
        return wrong("path contains NUL byte");
    } else if name.starts_with('/') || name.starts_with("\\\\") || drive {
        return wrong("absolute paths are not allowed");
    } else if name.contains('\\') {
        return wrong("backslash characters are not allowed in paths");
    }
    let mut parts = Vec::new();
    for part in name.split('/') {
        match part {
            "" | "." => {}
            ".." if parts.pop().is_none() => return wrong("path traversal segments (..) are not allowed"),
            ".." => {}
            part => parts.push(part),
        }
    }
    if parts.is_empty() {
        return wrong("path is required and must be a non-empty string");
    }
    match parts.iter().find(|part| HIDDEN.contains(part) || files::is_secret(part)) {
        Some(part) => fail(403, &format!("Access to '{part}' is forbidden")),
        None => Ok(parts.join("/")),
    }
}

async fn editable(app: &Shared, id: &str, user: Uuid) -> Result<Found, Failure> {
    let found = find(app, id, user).await?;
    if found.can_edit() { Ok(found) } else { fail(403, "You can only view this project") }
}

fn root(app: &Shared, found: &Found) -> PathBuf {
    app.projects.join(found.project["id"].as_str().unwrap_or_default())
}

fn missing<T>(name: &str) -> Result<T, Failure> {
    fail(404, &format!("File not found: {name}"))
}

pub async fn list(State(app): State<Shared>, User(user): User, Path(id): Path<String>) -> Answer {
    let root = root(&app, &find(&app, &id, user).await?);
    let names = spawn_blocking(move || {
        let mut names: Vec<_> = shown(&root).map(|file| file.name).collect();
        names.sort();
        names
    });
    data(names.await?)
}

pub async fn read(State(app): State<Shared>, User(user): User, Path((id, name)): One) -> Answer {
    let found = find(&app, &id, user).await?;
    let name = checked(&name)?;
    let (root, wanted) = (root(&app, &found), name.clone());
    let content = spawn_blocking(move || {
        let Some(path) = files::inside(&root, &wanted).filter(|path| path.is_file()) else { return missing(&wanted) };
        let size = fs::metadata(&path)?.len();
        if size > MAX_FILE as u64 {
            return fail(403, &format!("File exceeds max size ({size} > {MAX_FILE})"));
        }
        Ok(String::from_utf8_lossy(&fs::read(path)?).into_owned())
    });
    data(json!({ "path": name, "content": content.await?? }))
}

/// Writes it on disk and for those who have it open.
async fn save(app: &Shared, found: &Found, user: Uuid, name: &str, content: String, new: bool) -> Result<(), Failure> {
    if content.len() > MAX_FILE {
        return fail(403, "Content exceeds max file size");
    }
    let (root, wanted, text) = (root(app, found), name.to_owned(), content.clone());
    let written = spawn_blocking(move || {
        fs::create_dir_all(&root)?;
        if new && root.join(&wanted).symlink_metadata().is_ok() {
            return fail(409, "File already exists");
        }
        files::write(&root, &wanted, &text).or_else(|error| fail(403, &format!("Cannot write {wanted}: {error}")))
    });
    written.await??;
    let project = found.project["id"].as_str().unwrap_or_default();
    app.live.write(project, name, &content).await;
    app.db.all("UPDATE projects SET updated_at = now() WHERE id = $1", params![project]).await?;
    record(app, project, user, name, "file_save", "saved").await
}

async fn record(app: &Shared, project: &str, user: Uuid, name: &str, kind: &str, what: &str) -> Result<(), Failure> {
    let summary = format!("{what} {}", name.rsplit('/').next().unwrap_or(name));
    Ok(activity::record_about(app, project, user, kind, &summary, json!({ "filePath": name })).await?)
}

pub async fn write(
    State(app): State<Shared>,
    User(user): User,
    Path((id, name)): One,
    body: Json<MAX_FILE_BODY>,
) -> Answer {
    let found = editable(&app, &id, user).await?;
    let name = checked(&name)?;
    let body = body.value()?;
    let Some(content) = body["content"].as_str() else { return fail(400, "Content must be a string") };
    save(&app, &found, user, &name, content.to_owned(), false).await?;
    data(json!({ "path": name, "size": content.len(), "updatedAt": iso(Utc::now()) }))
}

pub async fn create(
    State(app): State<Shared>,
    User(user): User,
    Path(id): Path<String>,
    body: Json<MAX_FILE_BODY>,
) -> Answer {
    let found = editable(&app, &id, user).await?;
    let body = body.validated(&CREATE)?;
    let name = checked(body["path"].as_str().unwrap_or_default())?;
    save(&app, &found, user, &name, body["content"].as_str().unwrap_or_default().to_owned(), true).await?;
    answer(201, json!({ "data": { "path": name, "updatedAt": iso(Utc::now()) } }))
}

pub async fn remove(State(app): State<Shared>, User(user): User, Path((id, name)): One) -> Answer {
    let found = editable(&app, &id, user).await?;
    let name = checked(&name)?;
    let (root, wanted) = (root(&app, &found), name.clone());
    let removed = spawn_blocking(move || match files::inside(&root, &wanted).filter(|path| path.is_file()) {
        Some(path) => Ok(fs::remove_file(path)?),
        None => missing(&wanted),
    });
    removed.await??;
    record(&app, found.project["id"].as_str().unwrap_or_default(), user, &name, "file_delete", "deleted").await?;
    data(json!({ "deleted": true, "path": name }))
}

/// They wait for the disk and are large.
static DOWNLOADS: Semaphore = Semaphore::const_new(MAX_DOWNLOADS);

/// A zip with the files, on disk where only this can see it.
fn pack(root: &Folder) -> Result<File, Failure> {
    let mut zip = ZipWriter::new(tempfile::tempfile()?);
    let (mut size, mut count) = (0, 0);
    for file in shown(root) {
        size += file.size;
        if size > MAX_DOWNLOAD {
            return fail(413, "Project is too large to download");
        }
        // It may have gone since.
        let Ok(mut content) = File::open(&file.path) else { continue };
        zip.start_file(&file.name, SimpleFileOptions::default())?;
        io::copy(&mut io::Read::take(&mut content, file.size), &mut zip)?;
        count += 1;
    }
    if count == 0 {
        return fail(404, "No files to download");
    }
    let mut zip = zip.finish()?;
    zip.rewind()?;
    Ok(zip)
}

pub async fn download(State(app): State<Shared>, User(user): User, Path(id): Path<String>) -> Answer {
    let found = find(&app, &id, user).await?;
    let root = root(&app, &found);
    if !root.join("package.json").is_file() {
        return fail(400, "Project not scaffolded");
    }
    let turn = DOWNLOADS.acquire().await?;
    let zip = spawn_blocking(move || {
        let _turn = turn;
        pack(&root)
    });
    let zip = zip.await??;
    let headers = [
        (header::CONTENT_TYPE, "application/zip".to_owned()),
        (header::CONTENT_LENGTH, zip.metadata()?.len().to_string()),
        (header::CONTENT_DISPOSITION, format!("attachment; filename=\"project-{}.zip\"", &id[..8])),
    ];
    Ok((headers, Body::from_stream(ReaderStream::new(tokio::fs::File::from_std(zip)))).into_response())
}

/// Writes changes from the visual editor into the source of an element.
pub async fn adjust(
    State(app): State<Shared>,
    User(user): User,
    Path(id): Path<String>,
    body: Json<MAX_BODY>,
) -> Answer {
    let found = editable(&app, &id, user).await?;
    let body = body.value()?;
    let place = &body["sourceLocation"];
    if place.is_null() {
        return fail(400, "Missing sourceLocation");
    }
    let Some(file) = place["file"].as_str().filter(|file| !file.trim().is_empty()) else {
        return fail(400, "sourceLocation.file must be a non-empty string");
    };
    let Some(line) = place["line"].as_u64().filter(|line| *line > 0) else {
        return fail(400, "sourceLocation.line must be a positive integer");
    };
    let Some(column) = place["col"].as_u64() else {
        return fail(400, "sourceLocation.col must be a non-negative integer");
    };
    let Some(wanted) = body["changes"].as_array().filter(|changes| !changes.is_empty()) else {
        return fail(400, "changes must be a non-empty array");
    };
    if wanted.len() > MAX_CHANGES {
        return fail(400, &format!("changes must be at most {MAX_CHANGES}"));
    }
    for (at, change) in wanted.iter().enumerate() {
        let (kind, needed) = match change["type"].as_str() {
            Some("text") => ("text", ["oldText", "newText"]),
            Some("style") => ("style", ["property", "value"]),
            _ => return fail(400, &format!("changes[{at}].type must be \"text\" or \"style\"")),
        };
        let missing = |name: &str| change[name].as_str().is_none_or(|text| name == "property" && text.trim().is_empty());
        if let Some(name) = needed.into_iter().find(|name| missing(name)) {
            return fail(400, &format!("changes[{at}].{name} is required for {kind} changes"));
        }
    }
    let name = checked(file)?;
    let (root, path, body) = (root(&app, &found), name.clone(), body.clone());
    let changed = spawn_blocking(move || {
        let place = files::inside(&root, &path).filter(|path| path.is_file());
        let small = place.filter(|path| path.metadata().is_ok_and(|about| about.len() <= MAX_FILE as u64));
        let source = small.and_then(|path| files::read(&path))?;
        let changes = body["changes"].as_array()?.iter().map(|change| {
            let text = |name: &str| change[name].as_str().unwrap_or_default();
            match change["type"].as_str() {
                Some("text") => Change::Text { old: text("oldText"), new: text("newText") },
                _ => Change::Style { property: text("property"), value: text("value") },
            }
        });
        let changes: Vec<_> = changes.collect();
        let (new, done) = visual::apply(&path, source.clone(), line, column, &changes);
        Some((Some(new).filter(|new| *new != source), done))
    });
    let missing = || (None, wanted.iter().map(|_| Err("Element location failed: File not found".into())).collect());
    let (new, done): (_, Vec<Result<(), String>>) = changed.await?.unwrap_or_else(missing);
    if let Some(new) = new {
        save(&app, &found, user, &name, new, false).await?;
    }
    let applied = wanted.iter().zip(&done).map(|(change, done)| {
        let mut entry = json!({ "type": change["type"] });
        if change["type"] == "style" {
            entry["property"] = change["property"].clone();
        }
        entry["success"] = done.is_ok().into();
        if let Err(reason) = done {
            entry["reason"] = reason.as_str().into();
        }
        entry
    });
    let failed = done.iter().filter(|done| done.is_err()).count();
    let result = json!({ "success": failed == 0, "file": name, "applied": applied.collect::<Vec<_>>(), "failedCount": failed });
    answer(if failed == 0 { 200 } else { 207 }, json!({ "data": result }))
}
