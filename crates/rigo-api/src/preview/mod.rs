//! The servers that show projects while they are edited, one for each project
//! that somebody looks at.

pub mod events;
pub(crate) mod owners;
pub(crate) mod packages;
mod page;
pub(crate) mod program;
mod proxy;
pub(crate) mod setup;
mod socket;
mod start;
mod styles;
pub(crate) mod variables;

use std::{
    collections::{HashMap, HashSet},
    env::var,
    net::TcpListener,
    sync::Arc,
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::{TokioExecutor, TokioTimer},
};
use parking_lot::Mutex as Lock;
use serde_json::{Value, json};
use tokio::{
    sync::{OnceCell, mpsc, watch},
    time::timeout,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub use proxy::routes;

use crate::{
    Shared,
    db::iso,
    limits::{CONNECT_TIMEOUT, MAX_PREVIEWS, MAX_TRIED, MAX_TRYING, SERVER_IDLE, PREVIEW_STOP, TRIED_AGE},
    rate::Limiter,
};

#[derive(Clone, PartialEq)]
enum State {
    Starting,
    Ready,
    /// With the reason.
    Ended(String),
}

struct Server {
    port: u16,
    pid: Option<u32>,
    began: Instant,
    started: DateTime<Utc>,
    /// When somebody last looked at it.
    used: Instant,
    /// What people read instead of the page, while it installs something.
    busy: Option<String>,
    state: watch::Receiver<State>,
    stop: CancellationToken,
    /// Packages that it did not find.
    missing: mpsc::Sender<Vec<String>>,
}

pub struct Previews {
    host: String,
    /// After how long a server stops that nobody looks at.
    idle: Option<Duration>,
    /// The port of this program.
    api: u16,
    /// The first of the ports for servers.
    first: u16,
    servers: Lock<HashMap<Uuid, Server>>,
    pub events: events::Events,
    pub(crate) owners: owners::Owners,
    /// Packages that were installed for a project, or could not be.
    tried: Lock<HashMap<Uuid, (Instant, HashSet<String>)>>,
    /// Servers that could not start a moment ago. Pages ask again and again.
    failed: Lock<HashMap<Uuid, Instant>>,
    vault: OnceCell<rigo_vault::Vault>,
    client: Client<HttpConnector, axum::body::Body>,
    tokens: Limiter,
}

/// Where the server of a project is.
#[derive(Clone)]
pub struct Place {
    pub url: String,
    pub port: u16,
}

impl Previews {
    pub fn new(api: u16, first: u16) -> Self {
        let mut connector = HttpConnector::new();
        connector.set_connect_timeout(Some(CONNECT_TIMEOUT));
        connector.set_nodelay(true);
        connector.set_keepalive(Some(Duration::from_secs(25)));
        let client = Client::builder(TokioExecutor::new())
            .pool_timer(TokioTimer::new())
            .pool_idle_timeout(SERVER_IDLE)
            .build(connector);
        let idle = var("DEV_SERVER_IDLE_MS").ok().and_then(|text| text.parse().ok()).unwrap_or(15 * 60 * 1000);
        Self {
            host: var("DEV_SERVER_HOST").ok().filter(|host| !host.is_empty()).unwrap_or_else(|| "127.0.0.1".into()),
            idle: (idle > 0).then(|| Duration::from_millis(idle)),
            api,
            first,
            servers: Lock::default(),
            events: events::Events::default(),
            owners: owners::Owners::default(),
            tried: Lock::default(),
            failed: Lock::default(),
            vault: OnceCell::new(),
            client,
            tokens: Limiter::new(10, Duration::from_secs(60)),
        }
    }

    fn port(&self, servers: &HashMap<Uuid, Server>) -> Result<u16, String> {
        let used: Vec<_> = servers.values().map(|server| server.port).collect();
        let last = self.first + MAX_PREVIEWS - 1;
        let free = |port: &u16| !used.contains(port) && TcpListener::bind((&*self.host, *port)).is_ok();
        (self.first..=last).find(free).ok_or_else(|| {
            format!("No available ports in range {}-{last}. Stop a dev server that is not used and try again.", self.first)
        })
    }

    /// Where it is, once it runs.
    pub fn find(&self, project: Uuid) -> Option<Place> {
        let servers = self.servers.lock();
        let server = servers.get(&project).filter(|server| *server.state.borrow() == State::Ready)?;
        Some(Place { url: format!("http://{}:{}", self.host, server.port), port: server.port })
    }

    pub fn list(&self) -> Vec<Value> {
        let servers = self.servers.lock();
        let mut servers: Vec<_> = servers.iter().collect();
        servers.sort_by_key(|(_, server)| server.began);
        let shown = |(project, server): (&Uuid, &Server)| json!({
            "projectId": project.to_string(), "port": server.port, "pid": server.pid,
            "url": format!("http://{}:{}", self.host, server.port), "startedAt": iso(server.started),
            "uptimeMs": server.began.elapsed().as_millis() as u64, "ready": *server.state.borrow() == State::Ready,
            "alive": server.pid.is_some(),
        });
        servers.into_iter().map(shown).collect()
    }

    fn change(&self, project: Uuid, change: impl FnOnce(&mut Server)) {
        if let Some(server) = self.servers.lock().get_mut(&project) {
            change(server);
        }
    }

    /// Those of the packages that were not tried for this project lately.
    fn try_new(&self, project: Uuid, packages: Vec<String>) -> Vec<String> {
        if packages.is_empty() {
            return packages;
        }
        let mut tried = self.tried.lock();
        tried.retain(|_, (since, _)| since.elapsed() < TRIED_AGE);
        if tried.len() >= MAX_TRYING && !tried.contains_key(&project) {
            return Vec::new();
        }
        let (_, known) = tried.entry(project).or_insert_with(|| (Instant::now(), HashSet::new()));
        packages.into_iter().filter(|name| known.len() < MAX_TRIED && known.insert(name.clone())).collect()
    }

    /// Has the server of a project install what it did not find.
    fn miss(&self, project: Uuid, said: &str) {
        let packages = self.try_new(project, packages::not_found(said));
        if packages.is_empty() {
            return;
        }
        self.change(project, |server| {
            let _ = server.missing.try_send(packages);
        });
    }

    /// Stops the server of a project, if it runs, and waits for its end.
    pub async fn stop(&self, project: Uuid) {
        let running = self.servers.lock().get(&project).map(|server| (server.stop.clone(), server.state.clone()));
        if let Some((stop, state)) = running {
            stop.cancel();
            ended(state).await;
        }
    }

    pub async fn stop_all(&self) {
        let all: Vec<_> = self.servers.lock().values().map(|server| (server.stop.clone(), server.state.clone())).collect();
        all.iter().for_each(|(stop, _)| stop.cancel());
        let ends = all.into_iter().map(|(_, state)| ended(state));
        let _ = timeout(PREVIEW_STOP * 2, futures_util::future::join_all(ends)).await;
    }

    /// Forgets a project that is gone.
    pub async fn forget(&self, project: Uuid) {
        self.stop(project).await;
        self.events.forget(project);
        self.tried.lock().remove(&project);
    }
}

async fn ended(mut state: watch::Receiver<State>) -> String {
    match state.wait_for(|state| matches!(state, State::Ended(_))).await.map(|state| state.clone()) {
        Ok(State::Ended(why)) => why,
        _ => "Dev server stopped".into(),
    }
}

/// Starts the server of a project if it does not run, and waits until it can be
/// asked. It goes on when nobody waits any more.
pub async fn start(app: &Shared, project: Uuid, user: Option<Uuid>) -> Result<Place, String> {
    let mut state = {
        let mut servers = app.previews.servers.lock();
        if let Some(server) = servers.get_mut(&project) {
            server.used = Instant::now();
            server.state.clone()
        } else {
            let port = app.previews.port(&servers)?;
            let (tell, state) = watch::channel(State::Starting);
            let (missing, missed) = mpsc::channel(16);
            let stop = CancellationToken::new();
            let now = Instant::now();
            servers.insert(project, Server {
                port, pid: None, began: now, started: Utc::now(), used: now, busy: None, state: state.clone(), stop: stop.clone(), missing,
            });
            tokio::spawn(start::keep(Arc::clone(app), project, user, port, tell, stop, missed));
            state
        }
    };
    let now = state.wait_for(|state| *state != State::Starting).await.map(|state| state.clone());
    match now {
        Ok(State::Ended(why)) => Err(why),
        Err(_) => Err("Dev server stopped".into()),
        Ok(_) => {
            let port = app.previews.servers.lock().get(&project).map(|server| server.port).ok_or("Dev server stopped")?;
            Ok(Place { url: format!("/preview/{project}/"), port })
        }
    }
}

/// Whether there are files to show.
pub fn is_there(app: &Shared, project: Uuid) -> bool {
    app.projects.join(project.to_string()).join("package.json").is_file()
}

/// Starts it if the project has files.
pub async fn show(app: &Shared, project: Uuid, user: Option<Uuid>) -> Result<Option<Place>, String> {
    if is_there(app, project) { start(app, project, user).await.map(Some) } else { Ok(None) }
}

/// Starts it again, with what changed in the settings of the project.
pub async fn restart(app: &Shared, project: Uuid, user: Option<Uuid>) -> Result<Option<Place>, String> {
    app.previews.stop(project).await;
    packages::forget_prepared(&app.projects.join(project.to_string())).await;
    show(app, project, user).await
}
