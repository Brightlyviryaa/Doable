//! One server of a project, from what it needs before it starts to its end.

use std::{
    path::PathBuf,
    process::ExitStatus,
    sync::Arc,
    time::Duration,
};

use indexmap::IndexMap;
use parking_lot::Mutex as Lock;
use rigo_vault::JailedProcess;
use tokio::{
    sync::{mpsc, watch},
    task::JoinSet,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    State, events,
    owners::Part,
    packages::{self, npm},
    program::{Heard, Program},
    setup, styles, variables,
};
use crate::{
    Shared,
    limits::{ADD_TIMEOUT, NEEDS_TIMEOUT},
    params, redact,
};

/// The frameworks that can be shown.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Vite,
    Next,
}

impl Kind {
    /// The package that it is started with.
    fn tool(self) -> &'static str {
        match self {
            Self::Vite => "vite",
            Self::Next => "next",
        }
    }

    /// What it says when it is ready, and how long that may take.
    fn ready(self) -> (&'static [&'static str], Duration) {
        match self {
            Self::Vite => (&["Local:", "ready in"], Duration::from_secs(90)),
            Self::Next => (&["Ready in", "started server on", "Local:"], Duration::from_secs(120)),
        }
    }
}

struct Job {
    app: Shared,
    project: Uuid,
    user: Option<Uuid>,
    port: u16,
    folder: PathBuf,
    state: watch::Sender<State>,
    missing: mpsc::Receiver<Vec<String>>,
    /// All packages were installed again.
    renewed: bool,
}

/// What comes after a server.
enum Next {
    /// The same with what is new in the project.
    Again,
    Nothing(String),
}

pub async fn keep(
    app: Shared, project: Uuid, user: Option<Uuid>, port: u16, state: watch::Sender<State>, stop: CancellationToken,
    missing: mpsc::Receiver<Vec<String>>,
) {
    let folder = app.projects.join(project.to_string());
    let mut job = Job { app, project, user, port, folder, state, missing, renewed: false };
    let mut process = None;
    let why = tokio::select! {
        biased;
        () = stop.cancelled() => "Dev server stopped".to_owned(),
        why = job.run(&mut process) => why,
    };
    if let Some(process) = process {
        job.app.previews.owners.end(process, project).await;
    }
    job.app.previews.owners.release(project, Part::Preview);
    job.app.previews.servers.lock().remove(&project);
    job.state.send_replace(State::Ended(why));
}

fn code(status: &ExitStatus) -> String {
    status.code().map_or_else(|| "null".into(), |code| code.to_string())
}

/// What a step before the start could not do. The server may work without it.
fn note(project: Uuid, step: &str, result: Result<(), String>) {
    if let Err(error) = result {
        tracing::warn!("{step} of project {project} failed: {}", redact::text(&error));
    }
}

impl Job {
    async fn run(&mut self, process: &mut Option<JailedProcess>) -> String {
        loop {
            let next = self.serve(process).await;
            if let Some(process) = process.take() {
                self.app.previews.owners.end(process, self.project).await;
            }
            self.app.previews.change(self.project, |server| server.pid = None);
            match next {
                Ok(Next::Again) => {
                    self.state.send_replace(State::Starting);
                }
                Ok(Next::Nothing(why)) => return why,
                Err(why) => {
                    tracing::warn!("the server of project {} did not start: {}", self.project, redact::text(&events::without_colors(&why)));
                    return why;
                }
            }
        }
    }

    /// Shows people that something is installed.
    fn busy(&self, with: Option<String>) {
        self.app.previews.change(self.project, |server| server.busy = with);
    }

    async fn needs(&self, kind: Kind) -> Result<(), String> {
        let modules = self.folder.join("node_modules");
        let tool = kind.tool();
        if modules.join(tool).join("package.json").exists() && modules.join(".bin").join(tool).exists() {
            return Ok(());
        }
        self.app.previews.owners.take_back(&self.folder).await;
        packages::add(&self.folder, &[], NEEDS_TIMEOUT).await
    }

    /// Adds packages to a project. The linked ones are in the way of npm.
    async fn install(&self, names: &[String]) -> bool {
        self.busy(Some(names.join(", ")));
        self.app.previews.owners.take_back(&self.folder).await;
        let _ = tokio::fs::remove_dir_all(self.folder.join("node_modules/@doable")).await;
        let done = npm(&self.folder, names, ADD_TIMEOUT).await;
        let failed = match done {
            Ok(done) if done.ok => None,
            Ok(done) => Some(done.error),
            Err(error) => Some(error),
        };
        if let Some(error) = &failed {
            note(self.project, &format!("installing {}", names.join(", ")), Err(error.clone()));
        }
        self.busy(None);
        note(self.project, "linking the packages", setup::link(&self.folder).await);
        failed.is_none()
    }

    async fn prepare(&self, kind: Kind) {
        let (folder, project) = (&*self.folder, self.project);
        note(project, "installing", self.needs(kind).await);
        self.app.previews.owners.take_back(folder).await;
        if kind == Kind::Vite {
            note(project, "adding the plugin", setup::annotations(folder));
            note(project, "the settings", setup::vite(folder, project).await);
            note(project, "repairing Tailwind", styles::repair(folder).await);
            note(project, "repairing packages", packages::repair(folder).await);
        } else {
            note(project, "the settings", setup::next(folder));
        }
        note(project, "linking the packages", setup::link(folder).await);
        let missing = packages::missing(folder).await;
        let missing = self.app.previews.try_new(project, missing);
        if !missing.is_empty() {
            self.install(&missing).await;
        }
    }

    /// The program, its arguments and its environment.
    fn command(&self, kind: Kind, mut env: IndexMap<String, String>) -> (Vec<String>, IndexMap<String, String>) {
        let (host, port, project) = (self.app.previews.host.clone(), self.port.to_string(), self.project);
        let start = |path: &str| self.folder.join("node_modules").join(path).to_string_lossy().into_owned();
        let base = format!("/preview/{project}/");
        env.insert("DOABLE_PROJECT_ID".into(), project.to_string());
        env.insert("DOABLE_PROXY_URL".into(), format!("http://127.0.0.1:{}/__doable/connector-proxy", self.app.previews.api));
        env.insert("FORCE_COLOR".into(), "0".into());
        let args = match kind {
            Kind::Vite => {
                env.insert("BROWSER".into(), "none".into());
                let first = start("vite/bin/vite.js");
                let rest = ["--config", setup::VITE, "--host", &host, "--port", &port, "--strictPort", "--base", &base];
                [&*first].into_iter().chain(rest).map(str::to_owned).collect()
            }
            Kind::Next => {
                env.insert("DOABLE_BASE_PATH".into(), base);
                let own = env.get("NODE_OPTIONS").map(|own| format!("{own} ")).unwrap_or_default();
                let limit = self.folder.join(setup::FETCH_LIMIT_FILE);
                env.insert("NODE_OPTIONS".into(), format!("{own}--dns-result-order=ipv4first --require {}", limit.display()));
                [&*start("next/dist/bin/next"), "dev", "-H", &host, "-p", &port].map(str::to_owned).into()
            }
        };
        (args, env)
    }

    /// Runs it once, until its end or until something in the project is new.
    async fn serve(&mut self, held: &mut Option<JailedProcess>) -> Result<Next, String> {
        let (app, project) = (Arc::clone(&self.app), self.project);
        let previews = &app.previews;
        const QUERY: &str = "SELECT framework_id, workspace_id FROM projects WHERE id = $1";
        let row = app.db.one(QUERY, params![project]).await.map_err(|error| format!("Dev server failed to start: {error:#}"))?;
        let Some(row) = row else { return Err(format!("Project {project} not found")) };
        let workspace = row["workspace_id"].as_str().unwrap_or_default();
        let kind = match row["framework_id"].as_str() {
            None | Some("vite-react") => Kind::Vite,
            Some("nextjs-app") => Kind::Next,
            Some(other) => return Err(format!("No framework registered with id \"{other}\"")),
        };
        self.prepare(kind).await;

        let mut owner = previews.owners.of(project, &self.folder, Part::Preview).await;
        if let Some(uid) = owner
            && let Err(error) = previews.owners.give(&self.folder, uid).await
        {
            if error.starts_with("Sandbox UID") {
                return Err(error);
            }
            // It still runs apart from this program, but not from other projects.
            tracing::error!("project {project} has no user of its own: {error}");
            previews.owners.release(project, Part::Preview);
            owner = None;
        }
        let env = variables::read(&app, workspace, project, self.user, "development", kind == Kind::Next).await.unwrap_or_else(|error| {
            tracing::warn!("the variables of project {project} cannot be read: {error:?}");
            IndexMap::new()
        });
        let secrets = env.values().cloned();
        let filter = Arc::new(events::Filter::read(&app, workspace, &self.folder.to_string_lossy(), secrets).await);
        let (args, env) = self.command(kind, env);
        let program = Program { part: Part::Preview, project, folder: &self.folder, workspace, owner, args, env };
        let process = held.insert(program.start(&app).await.map_err(|error| format!("Dev server failed to start: {error}"))?);
        let pid = process.pid();
        previews.change(project, |server| server.pid = pid);

        let heard = Arc::new(Lock::new(Heard::new(1500)));
        let (ready, mut is_ready) = watch::channel(false);
        let ready = Arc::new(ready);
        let (words, limit) = kind.ready();
        let mut readers = JoinSet::new();
        let listener = || {
            let (app, heard, ready) = (Arc::clone(&app), Arc::clone(&heard), Arc::clone(&ready));
            move |line: &str| {
                heard.lock().add(line);
                if !*ready.borrow() && words.iter().any(|word| events::without_colors(line).contains(word)) {
                    ready.send_replace(true);
                }
                app.previews.miss(project, line);
            }
        };
        let place = || (Arc::clone(&app), project);
        if let Some(out) = process.take_stdout() {
            readers.spawn(events::read(out, "stdout", place(), Arc::clone(&filter), listener()));
        }
        if let Some(error) = process.take_stderr() {
            readers.spawn(events::read(error, "stderr", place(), filter, listener()));
        }

        // Some never say that they are ready.
        let ended = tokio::select! {
            status = process.wait() => Some(status.map_err(|error| error.to_string())?),
            _ = is_ready.wait_for(|ready| *ready) => None,
            () = sleep(limit) => None,
        };
        if let Some(status) = ended {
            let _ = timeout(Duration::from_secs(1), async { while readers.join_next().await.is_some() {} }).await;
            let said = heard.lock().text();
            return self.failed(kind, &status, &said).await;
        }
        if let Some(status) = check(process, &format!("http://{}:{}/preview/{project}/", previews.host, self.port)).await {
            return Err(format!("Dev server process exited (code {}) during health check.", code(&status)));
        }
        self.busy(None);
        previews.change(project, |server| server.used = std::time::Instant::now());
        self.state.send_replace(State::Ready);
        self.watch(process).await
    }

    /// Why it did not start, unless that can be repaired.
    async fn failed(&mut self, kind: Kind, status: &ExitStatus, said: &str) -> Result<Next, String> {
        if let Ok(names) = self.missing.try_recv()
            && self.install(&names).await
        {
            return Ok(Next::Again);
        }
        let broken = said.contains("ERR_MODULE_NOT_FOUND")
            && said.split("Cannot find module '").skip(1).any(|rest| rest.split('\'').next().is_some_and(|path| path.contains("/node_modules/")));
        if !broken {
            return Err(format!("Dev server exited with code {} before becoming ready.\nOutput: {said}", code(status)));
        }
        if !self.renewed {
            self.renewed = true;
            self.app.previews.owners.take_back(&self.folder).await;
            let _ = tokio::fs::remove_dir_all(self.folder.join("node_modules")).await;
            let result = self.needs(kind).await;
            let done = result.is_ok();
            note(self.project, "installing all packages again", result);
            if done {
                return Ok(Next::Again);
            }
        }
        Err(format!("Dev server crashed on a corrupt dependency (incomplete node_modules).\nOutput: {said}"))
    }

    async fn watch(&mut self, process: &mut JailedProcess) -> Result<Next, String> {
        let project = self.project;
        loop {
            let used = self.app.previews.servers.lock().get(&project).map(|server| server.used.elapsed()).unwrap_or_default();
            let left = self.app.previews.idle.map(|idle| idle.saturating_sub(used));
            if left == Some(Duration::ZERO) {
                return Ok(Next::Nothing("Dev server stopped, as nobody used it".into()));
            }
            tokio::select! {
                status = process.wait() => {
                    let status = status.map_err(|error| error.to_string())?;
                    return Ok(Next::Nothing(format!("Dev server exited with code {}", code(&status))));
                }
                () = sleep(left.unwrap_or(Duration::from_secs(3600))) => {}
                Some(mut names) = self.missing.recv() => {
                    // Often several are missing at once.
                    sleep(Duration::from_millis(500)).await;
                    while let Ok(more) = self.missing.try_recv() {
                        names.extend(more);
                    }
                    if self.install(&names).await {
                        self.busy(Some(RESTARTING.into()));
                        return Ok(Next::Again);
                    }
                }
            }
        }
    }
}

pub const RESTARTING: &str = "Restarting preview…";

/// Asks for the page until there is one. How the server ended, if it did.
async fn check(process: &mut JailedProcess, url: &str) -> Option<ExitStatus> {
    let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(2)).build().ok()?;
    for _ in 0..10 {
        let asked = client.get(url).header("accept", "text/html").send();
        tokio::select! {
            status = process.wait() => return status.ok(),
            answer = asked => {
                if answer.is_ok_and(|answer| answer.status().is_success() || answer.status() == 304) {
                    return None;
                }
            }
        }
        sleep(Duration::from_millis(500)).await;
    }
    // A page of an app may be broken; its server is not.
    None
}
