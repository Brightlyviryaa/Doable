//! Programs that work on what users and the AI wrote, kept apart from the
//! server and from each other.

mod profiles;
mod rules;

use std::{
    path::Path,
    time::{Duration, Instant},
};

use rigo_vault::{
    Host, StdioMode,
    SandboxProfile,
    process::{CaptureOptions, JailedProcess, Overflow, Stream, capture},
    sandbox::{FsIsolation, SandboxBackend, Sandboxes},
};
use serde_json::{Value, json};
use uuid::Uuid;

pub use profiles::About;

use crate::{
    App,
    db::json as as_json,
    limits::MAX_JAILED_OUTPUT,
    params,
};

/// The users on the server that projects have for themselves.
pub(crate) const OWNERS: std::ops::RangeInclusive<u32> = 10_001..=65_000;
pub(crate) const CHANGES_USER: &str = "/opt/doable/bin/sandbox-spawn";
const GRACE: Duration = Duration::from_secs(5);

pub struct Sandbox {
    known: Sandboxes,
    /// The one that the server has to use.
    wanted: Option<String>,
    /// `off`, `dev`, `staging` or `prod`.
    level: String,
    cache: String,
}

/// What is run, and for whom.
pub struct Place<'a> {
    pub project: Uuid,
    pub workspace: &'a str,
    pub user: Option<Uuid>,
}

/// Whose the files of a project are, when it has a user of its own.
pub fn owner(folder: &Path) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(folder).ok().map(|found| found.uid()).filter(|uid| OWNERS.contains(uid))
}

fn shown(stream: &Stream, name: &str) -> String {
    let mut text = stream.text();
    if stream.overflowed {
        text.push_str(&format!("\n[truncated: {name} exceeded 1 MB]"));
    }
    text
}

impl Sandbox {
    pub fn new(host: Host) -> Self {
        let var = |name: &str| host.var(name).map(str::trim).filter(|value| !value.is_empty()).map(str::to_owned);
        let level = var("DOABLE_HARDENING_LEVEL").map(|level| level.to_lowercase());
        rigo_vault::sandbox::sweep_stale_files(&host);
        Self {
            wanted: var("DOABLE_SANDBOX_BACKEND"),
            level: level.filter(|level| ["off", "staging", "prod"].contains(&level.as_str())).unwrap_or_else(|| "dev".into()),
            cache: var("NPM_CACHE_DIR").unwrap_or_else(|| "/var/cache/doable/npm".into()),
            known: Sandboxes::new(host),
        }
    }

    fn strict(&self) -> bool {
        matches!(self.level.as_str(), "staging" | "prod")
    }

    async fn backend(&self) -> Result<SandboxBackend, String> {
        let found = self.known.resolve(self.wanted.as_deref()).await.map_err(|error| {
            format!("{error} (hardening={}, source={})", self.level, if self.wanted.is_some() { "env" } else { "auto" })
        })?;
        if self.strict() && found.declared_layers().fs == FsIsolation::None {
            return Err(format!("{} does not hide the files of the server, which hardening={} asks for", found.id(), self.level));
        }
        Ok(found)
    }

    /// Says what there is. A server that has to be strict does not start without.
    pub async fn check(&self, app: &App) -> Result<(), String> {
        match self.backend().await {
            Ok(found) => {
                let system = rules::System::read(app).await.map_err(|failure| failure.reason())?;
                let none = profiles::About { root: "/".into(), owner: None, extra: Vec::new() };
                let profile = profiles::profile("ai-bash", &none, &system, &self.cache);
                let missing = found.declared_layers().missing(self.known.host(), &profile);
                tracing::info!("programs of projects run in {}; it does not enforce {missing:?}", found.id());
                Ok(())
            }
            Err(why) if self.strict() => Err(why),
            Err(why) => {
                tracing::warn!("programs of projects cannot be kept apart: {why}");
                Ok(())
            }
        }
    }

    /// Every way to keep programs apart, and whether it works here.
    pub async fn ways(&self) -> Value {
        json!(self.known.probe_all().await)
    }

    /// What a program of a kind may do in a workspace.
    pub async fn profile(&self, app: &App, workspace: &str, key: &str, about: &About) -> Result<SandboxProfile, String> {
        let read = async { tokio::try_join!(rules::System::read(app), rules::Own::read(app, workspace)) };
        let (system, own) = read.await.map_err(|failure| failure.reason())?;
        let mut profile = profiles::profile(key, about, &system, &self.cache);
        own.apply(&mut profile, &system)?;
        Ok(profile)
    }

    /// Starts a program that goes on until it is stopped.
    pub async fn open(&self, app: &App, workspace: &str, key: &str, about: &About, command: &str, args: &[String]) -> Result<JailedProcess, String> {
        let profile = self.profile(app, workspace, key, about).await?;
        let backend = self.backend().await?;
        self.known.layers().load_mac_profile(self.known.host()).await.map_err(|error| error.to_string())?;
        let plan = self.known.plan(backend, &profile, command, args).await.map_err(|error| error.to_string())?;
        plan.start(&about.root, StdioMode::Pipe).map_err(|error| format!("cannot start {}: {error}", backend.id()))
    }

    /// Runs a command to its end.
    pub async fn run(&self, app: &App, place: &Place<'_>, key: &str, command: &str, args: &[String]) -> Result<Value, String> {
        let root = app.projects.join(place.project.to_string());
        // What changes the user takes only these.
        let owner = owner(&root).or_else(|| Path::new(CHANGES_USER).exists().then_some(*OWNERS.end()));
        let about = About { owner, root, extra: Vec::new() };
        let profile = self.profile(app, place.workspace, key, &about).await?;
        let backend = self.backend().await?;
        self.known.layers().load_mac_profile(self.known.host()).await.map_err(|error| error.to_string())?;
        let started = (chrono::Utc::now(), Instant::now());
        let plan = self.known.plan(backend, &profile, command, args).await.map_err(|error| error.to_string())?;
        let options = CaptureOptions {
            timeout: Duration::from_millis(if profile.timeout_ms == 0 { 30_000 } else { profile.timeout_ms }),
            grace: Some(GRACE),
            max_bytes: MAX_JAILED_OUTPUT,
            overflow: Overflow::Discard,
        };
        let process = plan.start(&about.root, StdioMode::Pipe).map_err(|error| format!("cannot start {}: {error}", backend.id()))?;
        let done = capture(process, options).await.map_err(|error| error.to_string())?;
        let (out, error) = (shown(&done.stdout, "stdout"), shown(&done.stderr, "stderr"));
        let full = error.to_lowercase().contains("out of memory");
        let took = u64::try_from(started.1.elapsed().as_millis()).unwrap_or(u64::MAX);
        const RAN: &str = "
            INSERT INTO audit_sandbox_spawn (project_id, workspace_id, user_id, session_id, hardening, profile_id, backend_id,
              command, args, exit_code, duration_ms, oom_killed, timed_out, started_at, declared_layers)
            VALUES ($1::uuid, $2, $3, $1::uuid::text, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)";
        let values = params![
            place.project, place.workspace, place.user, &self.level, key, backend.id(), command, as_json(&json!(args)),
            done.status.code(), i32::try_from(took).unwrap_or(i32::MAX), full, done.timed_out, started.0.to_rfc3339(), as_json(&json!(backend.declared_layers())),
        ];
        if let Err(error) = app.db.all(RAN, values).await {
            tracing::warn!("what ran in project {} was not written down: {error:#}", place.project);
        }
        Ok(json!({
            "exitCode": done.status.code(), "stdout": out, "stderr": error, "durationMs": took, "oomKilled": full,
            "timedOut": done.timed_out, "backendId": backend.id(), "profileId": key,
        }))
    }

    /// A command of the AI, and what it gets to know of it.
    pub async fn bash(&self, app: &App, place: &Place<'_>, command: &str) -> Value {
        let args = ["-c".to_owned(), command.to_owned()];
        let done = match self.run(app, place, "ai-bash", "/bin/sh", &args).await {
            Ok(done) => done,
            Err(why) => return json!({ "success": false, "output": "", "error": format!("bash: sandbox spawn failed — {why}") }),
        };
        let (full, late) = (done["oomKilled"] == true, done["timedOut"] == true);
        let success = done["exitCode"] == 0 && !full;
        let took = &done["durationMs"];
        let error = done["stderr"].as_str().filter(|text| !text.is_empty()).map(|text| format!("\n[stderr]\n{text}"));
        json!({
            "success": success,
            "output": format!("{}{}", done["stdout"].as_str().unwrap_or_default(), error.unwrap_or_default()),
            "exitCode": done["exitCode"], "durationMs": took, "oomKilled": full, "backendId": done["backendId"], "profileId": done["profileId"],
            "message": if success {
                format!("Command exited 0 in {took}ms (backend={})", done["backendId"].as_str().unwrap_or_default())
            } else if full {
                format!("Command killed (OOM) after {took}ms")
            } else if late {
                format!("Command stopped after {took}ms, which is the limit")
            } else {
                format!("Command exited {} in {took}ms", done["exitCode"])
            },
        })
    }
}
