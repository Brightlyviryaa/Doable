//! Projects that are kept in step with a repository at GitHub.

use std::{collections::HashMap, path::PathBuf};

use aws_lc_rs::hmac::{HMAC_SHA256, Key, verify};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::HeaderMap,
};
use serde_json::{Value, json};
use tokio::{sync::Semaphore, task::spawn_blocking};
use uuid::Uuid;

use super::{projects, whole_number};
use crate::{
    Shared,
    git::{self, Merged, Remote, Repository},
    github::{self, Refused},
    http::{Answer, Failure, Json, PlatformAdmin, User, answer, data, fail, refuse},
    imported,
    limits::{MAX_CONNECTED, MAX_REMOTES, MAX_GITHUB_REPOSITORY},
    params,
};

type One = Path<String>;

static REMOTES: Semaphore = Semaphore::const_new(MAX_REMOTES);

fn failed<T>(status: u16, error: &str, message: &str) -> Result<T, Failure> {
    refuse(status, json!({ "error": error, "message": message }))
}

/// The token of a user, if it can still be read.
async fn token_of(app: &Shared, user: Uuid) -> Result<Option<String>, Failure> {
    const QUERY: &str = "
        SELECT pgp_sym_decrypt(access_token_encrypted::bytea, $2) AS token FROM github_user_tokens WHERE user_id = $1";
    match app.db.one(QUERY, params![user, &app.vault.passphrase]).await {
        Ok(row) => Ok(row.and_then(|row| row["token"].as_str().map(str::to_owned))),
        Err(error) => {
            tracing::warn!("cannot read a token of GitHub: {error:#}");
            Ok(None)
        }
    }
}

pub async fn account(State(app): State<Shared>, User(user): User) -> Answer {
    const QUERY: &str = "SELECT github_username, scopes, connected_at FROM github_user_tokens WHERE user_id = $1";
    let Some(known) = app.db.one(QUERY, params![user]).await? else {
        return data(json!({ "connected": false, "githubUsername": null }));
    };
    let name = match token_of(&app, user).await? {
        Some(token) => match github::login(&app, &token).await {
            Ok(name) => Some(Value::from(name)),
            // GitHub is away, which says nothing about the token.
            Err(Refused { status, .. }) if status.is_none_or(|status| status.is_server_error()) => {
                Some(known["github_username"].clone())
            }
            Err(_) => None,
        },
        None => None,
    };
    let Some(name) = name else {
        return data(json!({ "connected": false, "githubUsername": known["github_username"], "tokenExpired": true }));
    };
    data(json!({
        "connected": true, "githubUsername": name, "scopes": known["scopes"], "connectedAt": known["connected_at"],
    }))
}

pub async fn forget_account(State(app): State<Shared>, User(user): User) -> Answer {
    let revoked = match token_of(&app, user).await? {
        Some(token) => github::revoke(&app, &token).await,
        None => false,
    };
    app.db.all("DELETE FROM github_user_tokens WHERE user_id = $1", params![user]).await?;
    data(json!({ "disconnected": true, "grantRevoked": revoked }))
}

/// One that is given, or else the one of the user.
async fn any_token(app: &Shared, headers: &HeaderMap, user: Uuid) -> Result<Option<String>, Failure> {
    let given = headers.get("x-github-token").and_then(|token| token.to_str().ok()).filter(|token| !token.is_empty());
    match given {
        Some(token) => Ok(Some(token.to_owned())),
        None => token_of(app, user).await,
    }
}

const NO_TOKEN: &str = "No GitHub token available. Connect GitHub first.";

pub async fn repositories(State(app): State<Shared>, User(user): User, headers: HeaderMap) -> Answer {
    let Some(token) = any_token(&app, &headers, user).await? else { return fail(401, NO_TOKEN) };
    match github::repositories(&app, &token).await {
        Ok(found) => data(found),
        Err(error) => failed(500, "Failed to list repos", &error.reason),
    }
}

/// The id of the project, which the user may see or change.
async fn check(app: &Shared, id: &str, user: Uuid, change: bool) -> Result<String, Failure> {
    let found = projects::find(app, id, user).await?;
    if change && !found.can_edit() {
        return fail(403, "You can only view this project");
    }
    Ok(found.project["id"].as_str().unwrap_or_default().to_owned())
}

fn folder(app: &Shared, project: &str) -> PathBuf {
    app.projects.join(project)
}

async fn find(app: &Shared, project: &str) -> Result<Option<Value>, Failure> {
    const QUERY: &str = "
        SELECT id, repo_owner, repo_name, default_branch, last_synced_at, sync_status::text AS sync_status, created_by,
          (SELECT sha FROM github_commits WHERE connection_id = c.id ORDER BY created_at DESC, id LIMIT 1) AS sha
        FROM github_connections c WHERE project_id = $1";
    Ok(app.db.one(QUERY, params![project]).await?)
}

async fn mark(app: &Shared, project: &str, status: &str) -> Result<(), Failure> {
    const QUERY: &str = "
        UPDATE github_connections SET sync_status = $2::text::github_sync_status,
          last_synced_at = CASE WHEN $2::text = 'synced' THEN now() ELSE last_synced_at END
        WHERE project_id = $1";
    app.db.all(QUERY, params![project, status]).await?;
    Ok(())
}

async fn log(app: &Shared, project: &str, sha: &str, message: &str, author: &str, way: &str) -> Result<(), Failure> {
    const QUERY: &str = "
        INSERT INTO github_commits (connection_id, sha, message, author, branch, direction)
        SELECT id, $2, $3, $4, default_branch, $5 FROM github_connections WHERE project_id = $1";
    app.db.all(QUERY, params![project, sha, message, author, way]).await?;
    Ok(())
}

/// The files changed behind the back of the AI.
async fn tell(app: &Shared, project: &str) {
    const QUERY: &str = "SELECT pg_notify('project_context', $1::uuid::text)::text AS told";
    if let Err(error) = app.db.all(QUERY, params![project]).await {
        tracing::warn!("cannot tell that {project} changed: {error:#}");
    }
}

pub async fn status(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    let project = check(&app, &id, user, false).await?;
    let Some(one) = find(&app, &project).await? else {
        return data(json!({
            "connected": false, "status": "disconnected", "lastSyncedAt": null, "repoUrl": null, "branch": "main",
            "repoOwner": null, "repoName": null, "lastCommitSha": null,
        }));
    };
    let text = |name: &str| one[name].as_str().unwrap_or_default();
    data(json!({
        "connected": true, "status": one["sync_status"], "lastSyncedAt": one["last_synced_at"],
        "repoUrl": format!("https://github.com/{}/{}", text("repo_owner"), text("repo_name")),
        "branch": one["default_branch"], "repoOwner": one["repo_owner"], "repoName": one["repo_name"],
        "lastCommitSha": one["sha"], "ahead": 0, "behind": 0,
    }))
}

pub async fn commits(
    State(app): State<Shared>,
    User(user): User,
    Path(id): One,
    Query(asked): Query<HashMap<String, String>>,
) -> Answer {
    let project = check(&app, &id, user, false).await?;
    let number = |name: &str| asked.get(name).and_then(|text| whole_number(text)).filter(|number| *number != 0);
    let page = number("page").unwrap_or(1).clamp(1, 1_000_000);
    let size = number("pageSize").unwrap_or(20).clamp(1, 100);
    const QUERY: &str = r#"
        SELECT m.id, m.sha, m.message, m.author, m.branch, m.direction, m.created_at AS "createdAt"
        FROM github_commits m JOIN github_connections c ON c.id = m.connection_id
        WHERE c.project_id = $1 ORDER BY m.created_at DESC, m.id LIMIT $2 OFFSET $3"#;
    const COUNT: &str = "
        SELECT count(*)::int AS total FROM github_commits m JOIN github_connections c ON c.id = m.connection_id
        WHERE c.project_id = $1";
    let commits = app.db.all(QUERY, params![&project, size, (page - 1) * size]).await?;
    let total = app.db.one(COUNT, params![project]).await?.unwrap_or_default();
    data(json!({ "commits": commits, "total": total["total"] }))
}

/// Of a user, an organization or a repository. They become part of addresses.
fn is_name(name: &str) -> bool {
    let inside = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    (1..=100).contains(&name.len()) && name.chars().all(inside) && !matches!(name, "." | "..")
}

fn is_branch(name: &str) -> bool {
    let inside = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '+' | '#');
    let part = |part: &str| !part.is_empty() && !part.starts_with(['.', '-']) && !part.ends_with(".lock");
    let whole = name.len() <= 200 && name.chars().all(inside) && !name.contains("..") && !name.ends_with('.');
    whole && name.split('/').all(part)
}

/// Where a project goes to, and the token to go there with.
struct Way {
    url: String,
    branch: String,
    token: String,
}

impl Way {
    fn new(app: &Shared, owner: &str, name: &str, branch: &str, token: String) -> Self {
        Self { url: format!("{}/{owner}/{name}.git", app.auth.social.hosts.github), branch: branch.into(), token }
    }

    fn remote(&self) -> Remote<'_> {
        Remote { url: &self.url, branch: &self.branch, token: &self.token }
    }

    /// What was saved when the project was connected. Others than who did that
    /// need an account of their own.
    async fn find(app: &Shared, project: &str, user: Uuid, error: &str) -> Result<Self, Failure> {
        let Some(one) = find(app, project).await? else {
            return failed(500, error, &format!("No GitHub connection for project {project}"));
        };
        let token = if one["created_by"] == user.to_string() {
            const QUERY: &str = "
                SELECT pgp_sym_decrypt(access_token_encrypted::bytea, $2) AS token FROM github_connections
                WHERE project_id = $1";
            let row = app.db.one(QUERY, params![project, &app.vault.passphrase]).await?.unwrap_or_default();
            row["token"].as_str().map(str::to_owned)
        } else {
            token_of(app, user).await?
        };
        let Some(token) = token else { return failed(401, error, NO_TOKEN) };
        let text = |name: &str| one[name].as_str().unwrap_or_default();
        Ok(Self::new(app, text("repo_owner"), text("repo_name"), text("default_branch"), token))
    }
}

struct Connection<'a> {
    owner: &'a str,
    name: &'a str,
    branch: &'a str,
    token: &'a str,
}

async fn save(app: &Shared, project: &str, user: Uuid, new: &Connection<'_>) -> Result<(), Failure> {
    const QUERY: &str = "
        WITH named AS (UPDATE projects SET github_repo_url = 'https://github.com/' || $2 || '/' || $3 WHERE id = $1)
        INSERT INTO github_connections (project_id, repo_owner, repo_name, default_branch, access_token_encrypted, created_by)
        VALUES ($1, $2::text, $3::text, $4, pgp_sym_encrypt($5, $7), $6)
        ON CONFLICT (project_id) DO UPDATE SET repo_owner = excluded.repo_owner, repo_name = excluded.repo_name,
          default_branch = excluded.default_branch, access_token_encrypted = excluded.access_token_encrypted,
          webhook_secret_encrypted = NULL, created_by = excluded.created_by, updated_at = now()";
    let Connection { owner, name, branch, token } = *new;
    app.db.all(QUERY, params![project, owner, name, branch, token, user, &app.vault.passphrase]).await?;
    Ok(())
}

fn result(way: &str, sha: &str, message: &str, files: usize) -> Value {
    json!({ "direction": way, "commitSha": sha, "message": message, "filesChanged": files })
}

/// Sends a project to a repository, a new one or one that there is. What is in it
/// already is not replaced.
pub async fn connect(
    State(app): State<Shared>,
    User(user): User,
    Path(id): One,
    headers: HeaderMap,
    body: Json,
) -> Answer {
    const ERROR: &str = "Failed to connect GitHub";
    let project = check(&app, &id, user, true).await?;
    let body = body.value()?;
    let text = |name: &str| body[name].as_str().filter(|text| !text.is_empty());
    let token = match text("token") {
        Some(token) => Some(token.to_owned()),
        None => any_token(&app, &headers, user).await?,
    };
    let (Some(token), Some(owner), Some(name)) = (token, text("repoOwner"), text("repoName")) else {
        return fail(400, "Missing required fields: repoOwner, repoName (and a GitHub token)");
    };
    if !is_name(owner) || !is_name(name) || !text("branch").is_none_or(is_branch) {
        return fail(400, "Invalid repoOwner, repoName or branch");
    }
    let found = if body["createNew"] == true {
        let private = body["isPrivate"] != false;
        github::create(&app, &token, name, text("description").unwrap_or_default(), private).await
    } else {
        github::repository(&app, &token, owner, name).await
    };
    let found = match found {
        Ok(found) => found,
        Err(error) => return failed(500, ERROR, &error.reason),
    };
    // A new one may be of somebody else, and an old one may have a new name.
    let owner = found["owner"]["login"].as_str().filter(|name| is_name(name)).unwrap_or(owner);
    let name = found["name"].as_str().filter(|name| is_name(name)).unwrap_or(name);

    let folder = folder(&app, &project);
    if !folder.exists() {
        return failed(400, ERROR, "The project has no files yet");
    }
    let _permit = REMOTES.acquire().await?;
    let _changing = git::change(&project).await;
    let git = match Repository::ensure(&folder).await {
        Ok(git) => git,
        Err(error) => return failed(500, ERROR, &error),
    };
    let branch = match text("branch") {
        Some(branch) => branch.to_owned(),
        None => git.branch().await.ok().filter(|name| name != "master" && is_branch(name)).unwrap_or("main".into()),
    };
    let way = Way::new(&app, owner, name, &branch, token);
    const MESSAGE: &str = "Initial commit from Doable";
    let work = async {
        git.name_remote(&way.url).await?;
        git.commit(MESSAGE, "user").await?;
        match git.fetch(&way.remote()).await? {
            Some((_, behind)) if behind > 0 => Ok(None),
            _ => git.push(&way.remote(), false).await.map(Some),
        }
    };
    let sha = match work.await {
        Ok(sha) => sha,
        Err(error) => return failed(500, ERROR, &error),
    };
    save(&app, &project, user, &Connection { owner, name, branch: &branch, token: &way.token }).await?;
    let Some(sha) = sha else {
        mark(&app, &project, "diverged").await?;
        const FULL: &str = "The repository is not empty. The project is connected: pull to join both, or force push to \
                            replace what is in the repository.";
        return failed(409, "Conflict detected", FULL);
    };
    log(&app, &project, &sha, MESSAGE, "Doable", "push").await?;
    mark(&app, &project, "synced").await?;
    answer(201, json!({ "data": result("push", &sha, MESSAGE, 0) }))
}

pub async fn push(State(app): State<Shared>, User(user): User, Path(id): One, body: Json) -> Answer {
    const ERROR: &str = "Failed to push to GitHub";
    let project = check(&app, &id, user, true).await?;
    let body = body.value()?;
    let Some(message) = body["message"].as_str().filter(|text| !text.trim().is_empty() && !text.contains('\0')) else {
        return fail(400, "Missing required field: message");
    };
    let message: String = message.chars().take(5000).collect();
    let force = body["force"] == true;
    let way = Way::find(&app, &project, user, ERROR).await?;
    let folder = folder(&app, &project);
    if !folder.exists() {
        return failed(400, ERROR, "The project has no files yet");
    }

    let _permit = REMOTES.acquire().await?;
    let _changing = git::change(&project).await;
    let work = async {
        let git = Repository::ensure(&folder).await?;
        let new = git.commit(&message, "user").await?;
        if !force
            && let Some((_, behind)) = git.fetch(&way.remote()).await?
            && behind > 0
        {
            return Ok(Err(behind));
        }
        let sha = git.push(&way.remote(), force).await?;
        Ok::<_, String>(Ok((sha, new.map_or(message, |commit| commit.message))))
    };
    let (sha, message) = match work.await {
        Ok(Ok(done)) => done,
        Ok(Err(behind)) => {
            mark(&app, &project, "diverged").await?;
            let reason = format!("Remote has {behind} new commit(s) since last sync. Pull first or force push.");
            return failed(409, "Conflict detected", &reason);
        }
        Err(error) => return failed(500, ERROR, &error),
    };
    log(&app, &project, &sha, &message, "Doable", "push").await?;
    mark(&app, &project, "synced").await?;
    data(result("push", &sha, &message, 0))
}

/// Joins what is at GitHub with the project. With a side, that one wins where
/// both changed the same file.
async fn join(app: &Shared, project: &str, user: Uuid, side: Option<&str>, error: &str) -> Result<Value, Failure> {
    let way = Way::find(app, project, user, error).await?;
    let folder = folder(app, project);
    if !folder.exists() {
        return failed(400, error, "The project has no files yet");
    }
    let _permit = REMOTES.acquire().await?;
    let _changing = git::change(project).await;
    let work = async {
        let git = Repository::ensure(&folder).await?;
        git.commit("Auto-save before pull", "sync").await?;
        if git.fetch(&way.remote()).await?.is_none() {
            return Err(format!("the repository has no branch {}", way.branch));
        }
        let merged = git.merge(&way.remote(), side).await?;
        Ok((merged, git.resolve("HEAD").await.unwrap_or_default()))
    };
    let (files, sha) = match work.await {
        Ok((Merged::Done(files), sha)) => (files, sha),
        Ok((Merged::Conflicts(files), _)) => {
            mark(app, project, "diverged").await?;
            let shown = files.iter().take(20).map(String::as_str).collect::<Vec<_>>().join(", ");
            let reason = format!(
                "Merge conflicts in {} file(s): {shown}. Nothing was changed. Force push to keep the project as it is.",
                files.len()
            );
            return failed(409, "Conflict detected", &reason);
        }
        Err(reason) => return failed(500, error, &reason),
    };
    const MESSAGE: &str = "Pull from GitHub";
    log(app, project, &sha, MESSAGE, "Doable", "pull").await?;
    mark(app, project, "synced").await?;
    tell(app, project).await;
    Ok(result("pull", &sha, MESSAGE, files))
}

pub async fn pull(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    let project = check(&app, &id, user, true).await?;
    data(join(&app, &project, user, None, "Failed to pull from GitHub").await?)
}

pub async fn resolve(State(app): State<Shared>, User(user): User, Path(id): One, body: Json) -> Answer {
    let project = check(&app, &id, user, true).await?;
    let body = body.value()?;
    let Some(side) = body["strategy"].as_str().filter(|side| ["ours", "theirs"].contains(side)) else {
        return fail(400, "strategy must be \"ours\" or \"theirs\"");
    };
    join(&app, &project, user, Some(side), "Failed to resolve conflicts").await?;
    data(json!({ "resolved": true, "strategy": side }))
}

pub async fn disconnect(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    let project = check(&app, &id, user, true).await?;
    let folder = folder(&app, &project);
    if let Some(git) = Repository::open(&folder) {
        // There may be none.
        _ = git.forget_remote().await;
    }
    const QUERY: &str = "
        WITH named AS (UPDATE projects SET github_repo_url = NULL WHERE id = $1)
        DELETE FROM github_connections WHERE project_id = $1 RETURNING id";
    let gone = app.db.one(QUERY, params![project]).await?;
    data(json!({ "disconnected": gone.is_some() }))
}

/// Fills a new project with what is in a repository.
pub async fn import(State(app): State<Shared>, User(user): User, Path(id): One, body: Json) -> Answer {
    const ERROR: &str = "Failed to import from GitHub";
    let project = check(&app, &id, user, true).await?;
    let body = body.value()?;
    let text = |name: &str| body[name].as_str().filter(|text| !text.is_empty());
    let (Some(owner), Some(name)) = (text("repoOwner"), text("repoName")) else {
        return fail(400, "Missing required fields: repoOwner, repoName");
    };
    if !is_name(owner) || !is_name(name) || !text("branch").is_none_or(is_branch) {
        return fail(400, "Invalid repoOwner, repoName or branch");
    }
    let Some(token) = token_of(&app, user).await? else { return fail(401, NO_TOKEN) };
    let found = match github::repository(&app, &token, owner, name).await {
        Ok(found) => found,
        Err(error) => return failed(500, ERROR, &error.reason),
    };
    if found["size"].as_i64().is_some_and(|size| size > MAX_GITHUB_REPOSITORY) {
        return failed(413, ERROR, "The repository is too large");
    }
    let usual = found["default_branch"].as_str().filter(|name| is_branch(name)).unwrap_or("main");
    let branch = text("branch").unwrap_or(usual).to_owned();
    let way = Way::new(&app, owner, name, &branch, token);
    let folder = folder(&app, &project);
    let (sha, files) = {
        let _permit = REMOTES.acquire().await?;
        let _changing = git::change(&project).await;
        let work = async {
            let git = Repository::import(&folder, &way.remote()).await?;
            Ok::<_, String>((git.resolve("HEAD").await.unwrap_or_default(), git.files().await?))
        };
        match work.await {
            Ok(done) => done,
            Err(error) => return failed(500, ERROR, &error),
        }
    };
    const MESSAGE: &str = "Imported from GitHub";
    save(&app, &project, user, &Connection { owner, name, branch: &branch, token: &way.token }).await?;
    log(&app, &project, &sha, MESSAGE, "Doable", "pull").await?;
    mark(&app, &project, "synced").await?;
    tell(&app, &project).await;

    let look = move || (imported::uses_supabase(&folder), imported::persona(&folder));
    let (supabase, persona) = spawn_blocking(look).await?;
    // Only one of the project is there each time that its server starts.
    const CONNECTED: &str = "
        SELECT 1 FROM integration_connections
        WHERE integration_id = 'supabase' AND scope = 'project' AND project_id = $1 AND status = 'active' LIMIT 1";
    let missing = supabase && app.db.one(CONNECTED, params![&project]).await?.is_none();
    if let Some(persona) = persona {
        const QUERY: &str = "
            INSERT INTO project_ai_settings AS old (project_id, workspace_id, system_prompt_override, updated_by)
            SELECT id, workspace_id, $2, $3 FROM projects WHERE id = $1
            ON CONFLICT (project_id) DO UPDATE SET updated_by = excluded.updated_by,
              system_prompt_override = coalesce(old.system_prompt_override, excluded.system_prompt_override)";
        app.db.all(QUERY, params![project, persona, user]).await?;
    }
    answer(201, json!({ "data": result("pull", &sha, MESSAGE, files), "supabaseSetupRequired": missing }))
}

/// What GitHub tells about a push. Anyone could send this, so it is only a reason
/// to look at GitHub.
pub async fn webhook(State(app): State<Shared>, headers: HeaderMap, body: Bytes) -> Answer {
    let text = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    let Some(event) = text("x-github-event") else { return fail(400, "Missing X-GitHub-Event header") };
    let ignored = |message: String| {
        answer(202, json!({ "data": { "handled": false, "projectId": null, "message": message } }))
    };
    if event != "push" {
        return ignored(format!("Ignoring event type: {}", event.chars().take(100).collect::<String>()));
    }
    let Ok(push) = serde_json::from_slice::<Value>(&body) else { return fail(400, "Invalid JSON in request body") };
    let of = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let (owner, name) = (of(&push["repository"]["owner"]["login"]), of(&push["repository"]["name"]));
    let branch = of(&push["ref"]);
    let branch = branch.strip_prefix("refs/heads/").unwrap_or(&branch);
    if !is_name(&owner) || !is_name(&name) || !is_branch(branch) {
        return fail(400, "Invalid repository or ref");
    }

    const QUERY: &str = "
        SELECT project_id, pgp_sym_decrypt(access_token_encrypted::bytea, $4) AS token,
          pgp_sym_decrypt(webhook_secret_encrypted::bytea, $4) AS secret,
          (SELECT sha FROM github_commits WHERE connection_id = c.id ORDER BY created_at DESC, id LIMIT 1) AS sha
        FROM github_connections c
        WHERE lower(repo_owner) = lower($1) AND lower(repo_name) = lower($2) AND default_branch = $3
        ORDER BY project_id LIMIT $5";
    let values = params![&owner, &name, branch, &app.vault.passphrase, MAX_CONNECTED];
    let connected = app.db.all(QUERY, values).await?;
    if connected.is_empty() {
        return ignored(format!("No connection found for {owner}/{name}"));
    }
    let signed = |secret: &str| {
        let given = text("x-hub-signature-256").and_then(|given| hex::decode(given.strip_prefix("sha256=")?).ok());
        given.is_some_and(|given| verify(&Key::new(HMAC_SHA256, secret.as_bytes()), &body, &given).is_ok())
    };
    let trusted: Vec<_> =
        connected.iter().filter(|one| one["secret"].as_str().is_none_or(&signed)).collect();
    let Some(first) = trusted.first() else { return ignored("Invalid webhook signature".into()) };

    let _permit = REMOTES.acquire().await?;
    for one in &trusted {
        let (Some(project), Some(token)) = (one["project_id"].as_str(), one["token"].as_str()) else { continue };
        let last = match github::last_commit(&app, token, &owner, &name, branch).await {
            Ok(last) => last,
            Err(error) => {
                tracing::warn!("cannot look at the repository of {project}: {}", error.reason);
                continue;
            }
        };
        let Some(sha) = last["sha"].as_str().filter(|sha| git::is_sha(sha) && one["sha"] != **sha) else { continue };
        // It may be what was just pushed from here.
        let folder = folder(&app, project);
        if let Some(git) = Repository::open(&folder)
            && git.resolve(sha).await.is_some()
        {
            continue;
        }
        let about = &last["commit"];
        let author = about["author"]["name"].as_str().unwrap_or("GitHub");
        log(&app, project, sha, about["message"].as_str().unwrap_or_default(), author, "pull").await?;
        mark(&app, project, "behind").await?;
    }
    let commits = push["commits"].as_array().map_or(&[][..], Vec::as_slice);
    let count = |commit: &Value| {
        ["added", "removed", "modified"].iter().filter_map(|kind| commit[kind].as_array()).map(Vec::len).sum::<usize>()
    };
    let changes: usize = commits.iter().map(count).sum();
    let message = format!("Received {} commit(s) with {changes} file change(s)", commits.len());
    data(json!({ "handled": true, "projectId": first["project_id"], "message": message }))
}

/// Begins the history of all projects that have none.
pub async fn begin_all(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    const QUERY: &str = "
        SELECT p.id, c.repo_owner, c.repo_name FROM projects p LEFT JOIN github_connections c ON c.project_id = p.id
        WHERE NOT p.git_initialized AND p.deleted_at IS NULL ORDER BY p.created_at, p.id";
    let projects = app.db.all(QUERY, &[]).await?;
    let (mut begun, mut skipped, mut failures) = (0, 0, Vec::new());
    for one in &projects {
        let project = one["id"].as_str().unwrap_or_default();
        let folder = folder(&app, project);
        let _changing = git::change(project).await;
        let work = async {
            if !folder.exists() {
                return Err("Project directory does not exist".to_owned());
            }
            if Repository::open(&folder).is_some() {
                return Ok(false);
            }
            let git = Repository::create(&folder).await?;
            if let (Some(owner), Some(name)) = (one["repo_owner"].as_str(), one["repo_name"].as_str()) {
                git.name_remote(&Way::new(&app, owner, name, "main", String::new()).url).await?;
            }
            Ok(true)
        };
        match work.await {
            Ok(true) => begun += 1,
            Ok(false) => skipped += 1,
            Err(error) => {
                failures.push(json!({ "projectId": project, "error": error }));
                continue;
            }
        }
        app.db.all("UPDATE projects SET git_initialized = true WHERE id = $1", params![project]).await?;
    }
    data(json!({ "total": projects.len(), "migrated": begun, "skipped": skipped, "failed": failures }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_stay_in_their_place() {
        assert!(is_name("smart-stack-3.0") && is_branch("feature/a-b_1.x"));
        for name in ["", "..", "a/b", "a?b", "a b", "a%2f"] {
            assert!(!is_name(name), "{name}");
        }
        for name in ["", "-x", "a..b", "a//b", "/a", "a/", "a.lock", ".a", "a:b", "a b", "a~1", "a/-b"] {
            assert!(!is_branch(name), "{name}");
        }
    }
}
