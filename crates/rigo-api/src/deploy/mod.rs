//! Publishing: a project is built, its files are copied to where they are served
//! from, or its server is started.

mod build;
mod copy;
mod key;
mod place;
pub mod server;

use std::{io, path::{Path, PathBuf}, time::Instant};

use parking_lot::Mutex as Lock;
use serde_json::{Value, json};
use tokio::{sync::mpsc, task::spawn_blocking};
use uuid::Uuid;

use self::{build::Made, copy::{Copied, Copy}, place::Place};
use crate::{
    Shared, cloudflare, db,
    http::Failure,
    limits::MAX_LOG,
    params,
    preview::program::Heard,
};
pub use place::Publishing;

/// One time that a project is published.
pub struct Publish {
    pub id: Uuid,
    pub project: Uuid,
    pub user: Uuid,
    pub preview: bool,
    /// Wanted without a name of its own.
    pub by_path: bool,
}

/// Why something was not published.
pub struct Refused {
    pub why: String,
    pub code: Option<&'static str>,
}

impl Refused {
    fn new(code: &'static str, why: String) -> Self {
        Self { why, code: Some(code) }
    }
}

impl From<String> for Refused {
    fn from(why: String) -> Self {
        Self { why, code: None }
    }
}

impl From<Failure> for Refused {
    fn from(failure: Failure) -> Self {
        failure.reason().into()
    }
}

impl From<rigo_common::db::Error> for Refused {
    fn from(error: rigo_common::db::Error) -> Self {
        Failure::from(error).into()
    }
}

/// What is said meanwhile. Who follows it and is too slow misses some.
pub struct Log {
    heard: Lock<Heard>,
    lines: mpsc::Sender<String>,
}

impl Log {
    pub fn new() -> (Self, mpsc::Receiver<String>) {
        let (lines, following) = mpsc::channel(1024);
        (Self { heard: Lock::new(Heard::new(MAX_LOG)), lines }, following)
    }

    fn say(&self, line: &str) {
        // Postgres does not take it.
        let line = line.replace('\0', "");
        self.heard.lock().add(&line);
        let _ = self.lines.try_send(line + "\n");
    }

    fn text(&self) -> String {
        self.heard.lock().text()
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Vite,
    Next,
    Tanstack,
}

impl Kind {
    /// The package that builds it.
    fn tool(self) -> &'static str {
        if self == Self::Next { "next" } else { "vite" }
    }
}

#[derive(Clone)]
struct Project {
    kind: Kind,
    framework: String,
    workspace: String,
    name: String,
    folder: PathBuf,
    subdomain: Option<String>,
    /// Whether visitors reach a server of it now.
    serves: bool,
}

impl Project {
    async fn find(app: &Shared, id: Uuid) -> Result<Self, Refused> {
        const QUERY: &str = "
            SELECT p.framework_id, p.workspace_id, p.name, p.subdomain,
              p.published_url IS NOT NULL AND coalesce(r.runtime_kind = 'process' AND r.systemd_unit IS NOT NULL, false) AS serves
            FROM projects p LEFT JOIN project_runtime r ON r.project_id = p.id WHERE p.id = $1";
        let row = app.db.one(QUERY, params![id]).await?.ok_or_else(|| format!("Project {id} not found"))?;
        let folder = app.projects.join(id.to_string());
        if !folder.join("package.json").is_file() {
            return Err("The project has no files to publish yet".to_owned().into());
        }
        let framework = row["framework_id"].as_str().unwrap_or("vite-react");
        let kind = match framework {
            "nextjs-app" => Kind::Next,
            "vite-react" if build::is_tanstack(&folder).await => Kind::Tanstack,
            "vite-react" => Kind::Vite,
            other => return Err(format!("No framework registered with id \"{other}\"").into()),
        };
        let text = |name: &str| row[name].as_str().unwrap_or_default().to_owned();
        let subdomain = Some(text("subdomain")).filter(|name| !name.is_empty());
        let (framework, workspace, name, serves) = (framework.to_owned(), text("workspace_id"), text("name"), row["serves"] == true);
        Ok(Self { kind, framework, workspace, name, folder, subdomain, serves })
    }

    #[cfg(test)]
    fn test(folder: &Path) -> Self {
        let text = String::new;
        Self { kind: Kind::Vite, framework: text(), workspace: text(), name: text(), folder: folder.into(), subdomain: None, serves: false }
    }

    /// The address of the project, which it keeps.
    async fn subdomain(&self, app: &Shared, id: Uuid) -> Result<String, Refused> {
        if let Some(name) = &self.subdomain {
            return Ok(name.clone());
        }
        // Another one may have it, or have been faster to give this one a name.
        const QUERY: &str = "
            UPDATE projects SET subdomain = coalesce(nullif(subdomain, ''), $2)
            WHERE id = $1 AND NOT EXISTS (SELECT 1 FROM projects WHERE subdomain = $2) RETURNING subdomain";
        for _ in 0..5 {
            let row = app.db.one(QUERY, params![id, place::address(&self.name)?]).await?.unwrap_or_default();
            if let Some(name) = row["subdomain"].as_str() {
                return Ok(name.to_owned());
            }
        }
        Err("There is no free address for this project. Try again.".to_owned().into())
    }
}

const UNWRITABLE: &str = "Publishing is temporarily unavailable on this server while an operator finishes the storage configuration. \
                          Please try again in a few minutes.";

/// Whether sites can be written at all, before a build that takes long.
async fn check_folder(app: &Shared) -> Result<(), Refused> {
    let folder = PathBuf::from(&app.sites.folder);
    let check = move || {
        std::fs::create_dir_all(&folder)?;
        tempfile::Builder::new().prefix(".doable-").tempfile_in(&folder).map(|_| ())
    };
    spawn_blocking(check).await.map_err(|error| error.to_string())?.map_err(|error| {
        tracing::error!("cannot write to {}, where sites are: {error}", app.sites.folder);
        Refused::new("sites_dir_unwritable", UNWRITABLE.into())
    })
}

/// Has the name of a site point here. This takes a while to be known everywhere,
/// so it starts before the build.
fn announce(app: &Shared, host: String) {
    let app = app.clone();
    tokio::spawn(async move {
        let point = async {
            let Some(tunnel) = app.cloudflare.tunnel.clone() else { return Ok(()) };
            if cloudflare::setting(&app, "dns_mode").await?.as_deref() == Some("wildcard") {
                return Ok(());
            }
            let token = cloudflare::token(&app).await?.text;
            if token.is_some() {
                app.cloudflare.point(token.as_deref(), &host, &format!("{tunnel}.cfargotunnel.com")).await?;
            }
            Ok::<_, Failure>(())
        };
        if let Err(error) = point.await {
            tracing::warn!("cannot make the name {host}: {error:?}");
        }
    });
}

/// Whether sites get names of their own.
async fn has_names(app: &Shared) -> Result<bool, Failure> {
    match app.sites.publishing.names {
        Some(named) => Ok(named),
        None => Ok(app.cloudflare.tunnel.is_some() || cloudflare::setting(app, "dns_mode").await?.as_deref() == Some("wildcard")),
    }
}

/// Copies files next to where they are served from, and then puts them there.
fn put_files(project: &Path, from: &Path, to: &Path, key: Option<&str>) -> io::Result<Vec<Copied>> {
    let new = to.with_extension("new");
    copy::remove(&new)?;
    let copied = Copy::new(project, false)?.all(from, &new);
    let result = copied.and_then(|copied| {
        let page = new.join("index.html");
        if let Some(key) = key
            && let Ok(text) = std::fs::read_to_string(&page)
            && let Some(text) = key::inject(&text, key)
        {
            std::fs::write(&page, text)?;
        }
        copy::replace(&new, to)?;
        Ok(copied)
    });
    if result.is_err() {
        let _ = copy::remove(&new);
    }
    result
}

/// Writes down what was published.
async fn note(app: &Shared, publish: &Publish, files: Vec<Copied>) -> Result<(), Refused> {
    const QUERY: &str = "
        INSERT INTO deployment_artifacts (deployment_id, file_path, file_size, content_hash)
        SELECT $1, path, least(size, 2147483647)::int, hash FROM jsonb_to_recordset($2::jsonb) AS file(path text, size bigint, hash text)
        ON CONFLICT DO NOTHING";
    let clean = |name: &str| name.replace('\0', "");
    for part in files.chunks(1000) {
        let rows = part.iter().map(|file| json!({ "path": clean(&file.name), "size": file.size, "hash": file.hash }));
        app.db.all(QUERY, params![publish.id, db::json(&rows.collect::<Value>())]).await?;
    }
    Ok(())
}

const STATUS: &str = "
    UPDATE deployments SET status = $2::text::deployment_status, started_at = coalesce(started_at, now()), adapter = $3,
      build_time_ms = coalesce($4, build_time_ms), build_log = $5 WHERE id = $1";

/// Copies or starts what was built.
async fn serve(app: &Shared, publish: &Publish, project: &Project, made: Made, place: &Place, key: Option<String>, log: &Log)
    -> Result<Vec<Copied>, Refused>
{
    let subdomain = &*place.subdomain;
    match (made, &place.host) {
        (Made::Files(from), _) => {
            let (to, folder) = (place.folder.clone(), project.folder.clone());
            let copied = spawn_blocking(move || put_files(&folder, &from, &to, key.as_deref())).await.map_err(|error| error.to_string())?;
            let copied = copied.map_err(|error| format!("Failed to copy the site: {error}"))?;
            // It may have had a server until now.
            if !publish.preview || !project.serves {
                server::forget(app, publish.project, subdomain, &project.framework).await?;
            }
            Ok(copied)
        }
        (Made::Server, Some(host)) => server::publish(app, publish, project, (subdomain, host), key, log).await,
        (Made::Server, None) => Err("This project needs a server, which is only possible under a name of its own".to_owned().into()),
    }
}

async fn attempt(app: &Shared, publish: &Publish, log: &std::sync::Arc<Log>) -> Result<(), Refused> {
    let project = Project::find(app, publish.project).await?;
    if project.kind != Kind::Vite && publish.preview && project.serves {
        return Err("This project has a server, and there can only be one: that of the published site. Publish it, or unpublish it first."
            .to_owned().into());
    }
    check_folder(app).await?;
    let named = project.kind != Kind::Vite || (!publish.by_path && has_names(app).await?);
    let subdomain = project.subdomain(app, publish.project).await?;
    let place = app.sites.place(&subdomain, publish.preview, named);
    let adapter = if named { "doable-cloud" } else { "doable-path" };
    log.say("Starting build...");
    app.db.all(STATUS, params![publish.id, "building", adapter, None::<i32>, log.text()]).await?;
    if let Some(host) = &place.host {
        announce(app, host.clone());
    }
    let key = match key::ensure(app, &project.workspace, publish, &project.folder, &place.url).await {
        Ok(key) => key,
        Err(error) => {
            tracing::warn!("project {} is published without a key: {error:?}", publish.project);
            None
        }
    };

    let start = Instant::now();
    let result = async {
        let made = build::build(app, publish, &project, &place.base, log).await;
        let took = start.elapsed().as_millis() as i32;
        let status = if made.is_ok() { "deploying" } else { "building" };
        if made.is_ok() {
            log.say("Deploying...");
        }
        app.db.all(STATUS, params![publish.id, status, adapter, took, log.text()]).await?;
        let start = Instant::now();
        let files = serve(app, publish, &project, made?, &place, key, log).await?;
        Ok::<_, Refused>((files, start.elapsed().as_millis() as i32))
    };
    let result = result.await;
    // What still runs of the project gets its files back.
    if let Some(owner) = app.previews.owners.now(publish.project)
        && let Err(error) = app.previews.owners.give(&project.folder, owner).await
    {
        tracing::warn!("project {} is not given back to its user: {error}", publish.project);
    }
    let (files, took) = result?;
    note(app, publish, files).await?;
    log.say(&format!("\nDeployed to {}", place.url));
    const LIVE: &str = "
        WITH shown AS (UPDATE projects SET published_url = $2, status = 'published' WHERE id = $5 AND $6)
        UPDATE deployments SET status = 'live', url = $2, build_log = $3, deploy_time_ms = $4, completed_at = now() WHERE id = $1";
    app.db.all(LIVE, params![publish.id, &place.url, log.text(), took, publish.project, !publish.preview]).await?;
    Ok(())
}

/// Publishes a project. The database has how it went.
pub async fn run(app: &Shared, publish: &Publish, log: &std::sync::Arc<Log>) -> Result<(), Refused> {
    let result = attempt(app, publish, log).await;
    if let Err(refused) = &result {
        log.say(&format!("\nERROR: {}", refused.why));
        const FAILED: &str = "
            UPDATE deployments SET status = 'failed', build_log = $2, error_message = $3, completed_at = now() WHERE id = $1";
        app.db.all(FAILED, params![publish.id, log.text(), refused.why.replace('\0', "")]).await?;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_take_the_place_of_the_old_ones() {
        let place = tempfile::tempdir().unwrap();
        let at = |name: &str| place.path().join(name);
        let put = |name: &str, text: &str| crate::files::write(place.path(), name, text).unwrap();
        put("dist/index.html", "<head></head>");
        put("sites/a/live/old.js", "");
        let files = put_files(place.path(), &at("dist"), &at("sites/a/live"), Some("k")).unwrap();
        assert_eq!(files.len(), 1);
        assert!(!at("sites/a/live/old.js").exists() && !at("sites/a/live.new").exists());
        assert!(std::fs::read_to_string(at("sites/a/live/index.html")).unwrap().contains("TOKEN=\"k\""));
        // What cannot be copied leaves the old ones.
        assert!(put_files(place.path(), &at("none"), &at("sites/a/live"), None).is_err());
        assert!(at("sites/a/live/index.html").exists());
    }
}
