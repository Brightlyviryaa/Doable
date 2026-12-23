//! What requests took, and what they did, for admins of the platform. How much
//! is written down is set for all, and for some for a while.

use std::{
    collections::HashMap,
    env::var,
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    extract::{Request, State},
    http::header::AUTHORIZATION,
    middleware::Next,
    response::Response,
};
use chrono::{DateTime, TimeDelta, Utc};
use parking_lot::Mutex;
use regex::Regex;
use rigo_common::db::Error;
use serde_json::{Value, json};
use tokio::{sync::mpsc, time::interval};
use uuid::Uuid;

use crate::{
    Shared,
    limits::{MAX_CHILDREN, MAX_OVERRIDES, MAX_SPANS},
    params, redact,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Off,
    /// Only requests at which this server failed.
    ErrorsOnly,
    /// A part of them, by chance.
    Sampled,
    Full,
    Debug,
}

const LEVELS: [(&str, Level); 5] = [
    ("off", Level::Off), ("errors-only", Level::ErrorsOnly), ("sampled", Level::Sampled), ("full", Level::Full), ("debug", Level::Debug),
];

impl Level {
    pub fn parse(name: &str) -> Option<Self> {
        LEVELS.iter().find(|(known, _)| *known == name).map(|(_, level)| *level)
    }

    pub fn name(self) -> &'static str {
        LEVELS.iter().find(|(_, level)| *level == self).map_or("off", |(name, _)| name)
    }
}

/// Until when something else holds for a user, a workspace or some routes.
type For = (Level, DateTime<Utc>);

#[derive(Default)]
struct Overrides {
    users: HashMap<Uuid, For>,
    workspaces: HashMap<Uuid, For>,
    routes: Vec<(Regex, For)>,
}

struct Finished {
    name: String,
    trace: String,
    started: DateTime<Utc>,
    took: i64,
    user: Option<Uuid>,
    workspace: Option<Uuid>,
    project: Option<Uuid>,
    failed: bool,
    /// The first one is the request itself.
    spans: Vec<Value>,
}

pub struct Spans {
    level: Mutex<Level>,
    ratio: f64,
    overrides: Mutex<Arc<Overrides>>,
    finished: mpsc::Sender<Finished>,
    waiting: Mutex<Option<mpsc::Receiver<Finished>>>,
}

/// What is known of a request while it runs.
struct Running {
    trace: String,
    root: String,
    children: Mutex<Vec<Value>>,
}

tokio::task_local! {
    static RUNNING: Arc<Running>;
}

fn number(bytes: usize) -> String {
    Uuid::new_v4().simple().to_string()[..bytes * 2].to_owned()
}

fn millis(took: Duration) -> i64 {
    i64::try_from(took.as_millis()).unwrap_or(i64::MAX)
}

impl Spans {
    pub fn new(level: Level, ratio: f64) -> Self {
        let (finished, waiting) = mpsc::channel(MAX_SPANS);
        Self { level: Mutex::new(level), ratio, overrides: Mutex::default(), finished, waiting: Mutex::new(Some(waiting)) }
    }

    pub fn from_env() -> Self {
        let level = var("TRACING_LEVEL").ok().and_then(|name| Level::parse(&name)).unwrap_or(Level::Off);
        let ratio = var("TRACING_SAMPLE_RATIO").ok().and_then(|text| text.parse().ok()).unwrap_or(0.05);
        Self::new(level, ratio)
    }

    pub fn level(&self) -> Level {
        *self.level.lock()
    }

    /// Gives the one until now.
    pub fn set(&self, level: Level) -> Level {
        std::mem::replace(&mut self.level.lock(), level)
    }

    fn decide(&self, user: Option<Uuid>, workspace: Option<Uuid>, name: &str) -> Level {
        let overrides = self.overrides.lock().clone();
        let now = Utc::now();
        let valid = |(level, until): &For| (*until > now).then_some(*level);
        user.and_then(|user| overrides.users.get(&user))
            .and_then(valid)
            .or_else(|| workspace.and_then(|workspace| overrides.workspaces.get(&workspace)).and_then(valid))
            .or_else(|| overrides.routes.iter().filter(|(route, _)| route.is_match(name)).find_map(|(_, found)| valid(found)))
            .unwrap_or_else(|| self.level())
    }

    fn is_off(&self) -> bool {
        let overrides = self.overrides.lock();
        self.level() == Level::Off && overrides.users.is_empty() && overrides.workspaces.is_empty() && overrides.routes.is_empty()
    }
}

/// Learns of what holds for some.
pub async fn refresh(app: &Shared) -> Result<(), Error> {
    const QUERY: &str = "
        SELECT scope, scope_value, level, expires_at FROM tracing_overrides
        WHERE revoked_at IS NULL AND expires_at > now() ORDER BY granted_at DESC LIMIT $1";
    let mut found = Overrides::default();
    // The newest counts, so the others are replaced by it.
    for row in app.db.all(QUERY, params![MAX_OVERRIDES]).await?.iter().rev() {
        let text = |name: &str| row[name].as_str().unwrap_or_default();
        let until = DateTime::parse_from_rfc3339(text("expires_at"));
        let (Some(level), Ok(until)) = (Level::parse(text("level")), until) else { continue };
        let value = (level, until.to_utc());
        match (text("scope"), text("scope_value").parse(), Regex::new(text("scope_value"))) {
            ("user", Ok(id), _) => drop(found.users.insert(id, value)),
            ("workspace", Ok(id), _) => drop(found.workspaces.insert(id, value)),
            ("route", _, Ok(route)) => found.routes.insert(0, (route, value)),
            _ => {}
        }
    }
    *app.spans.overrides.lock() = Arc::new(found);
    Ok(())
}

/// Something that a request does and that takes time.
pub struct Child {
    running: Option<Arc<Running>>,
    name: String,
    kind: &'static str,
    since: (DateTime<Utc>, Instant),
}

impl Child {
    pub fn start(name: String, kind: &'static str) -> Self {
        Self { running: RUNNING.try_with(Clone::clone).ok(), name, kind, since: (Utc::now(), Instant::now()) }
    }

    pub fn end(self, about: Value, error: Option<&str>) {
        let Some(running) = self.running else { return };
        let mut children = running.children.lock();
        if children.len() < MAX_CHILDREN {
            let (started, since) = self.since;
            children.push(span(&running.trace, &number(8), Some(&running.root), &self.name, self.kind, (started, millis(since.elapsed())), about, error));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn span(
    trace: &str,
    id: &str,
    parent: Option<&str>,
    name: &str,
    kind: &str,
    (started, took): (DateTime<Utc>, i64),
    about: Value,
    error: Option<&str>,
) -> Value {
    let message = error.map(|error| redact::text(&error.chars().take(1000).collect::<String>()));
    let exception = message.as_ref().map(|message| json!({ "message": message }));
    json!({
        "span_id": id, "trace_id": trace, "parent_span_id": parent, "name": name, "service": "doable-api", "kind": kind,
        "started_at": started, "ended_at": started + TimeDelta::milliseconds(took), "duration_ms": took,
        "status_code": if error.is_some() { "ERROR" } else { "OK" }, "status_message": message, "attributes": about,
        "events": [], "exception": exception,
    })
}

/// The part of an address that a route calls `{name}`.
fn part(route: &str, path: &str, name: &str) -> Option<Uuid> {
    let mut parts = route.split('/').zip(path.split('/'));
    parts.find(|(known, _)| known.strip_prefix('{').and_then(|known| known.strip_suffix('}')) == Some(name))?.1.parse().ok()
}

/// Around every route.
pub async fn record(State((app, route)): State<(Shared, Arc<str>)>, request: Request, next: Next) -> Response {
    if app.spans.is_off() {
        return next.run(request).await;
    }
    let method = request.method().clone();
    let name = format!("{method} {route}");
    let path = request.uri().path().to_owned();
    let token = request.headers().get(AUTHORIZATION).and_then(|value| value.to_str().ok()).and_then(|value| value.strip_prefix("Bearer "));
    let user = token.and_then(|token| app.tokens.check(token).ok()).and_then(|user| user.user_id.parse().ok());
    let text = |id: Option<Uuid>| id.map(|id| id.to_string());
    let (workspace, project) = (part(&route, &path, "workspace"), part(&route, &path, "project"));
    let level = app.spans.decide(user, workspace, &name);
    let by_chance = || {
        let [first, second, ..] = Uuid::new_v4().into_bytes();
        f64::from(u16::from_be_bytes([first, second])) / 65536.0 < app.spans.ratio
    };
    if level == Level::Off || (level == Level::Sampled && !by_chance()) {
        return next.run(request).await;
    }
    let running = Arc::new(Running { trace: number(16), root: number(8), children: Mutex::default() });
    let (started, since) = (Utc::now(), Instant::now());
    let response = RUNNING.scope(running.clone(), next.run(request)).await;
    let status = response.status();
    let failed = status.is_server_error();
    if level == Level::ErrorsOnly && !failed {
        return response;
    }
    let took = millis(since.elapsed());
    let about = json!({
        "http.method": method.as_str(), "http.route": *route, "http.status_code": status.as_u16(), "doable.sampling.level": level.name(),
        "request_id": response.headers().get("x-request-id").and_then(|id| id.to_str().ok()),
        "user_id": text(user), "workspace_id": text(workspace), "project_id": text(project),
    });
    let error = failed.then(|| format!("HTTP {}", status.as_u16()));
    let mut spans = vec![span(&running.trace, &running.root, None, &name, "server", (started, took), about, error.as_deref())];
    spans.append(&mut running.children.lock());
    let trace = running.trace.clone();
    // If the database is slow, this is not what it should be busy with.
    let _ = app.spans.finished.try_send(Finished { name, trace, started, took, user, workspace, project, failed, spans });
    response
}

async fn save(app: &Shared, all: &[Finished]) -> Result<(), Error> {
    const TRACES: &str = "
        INSERT INTO traces (trace_id, started_at, ended_at, duration_ms, workspace_id, user_id, project_id, root_span_name, status,
          error_count, span_count, services)
        SELECT trace_id, started_at, ended_at, duration_ms, workspace_id, user_id, project_id, name, status, errors, spans,
          ARRAY['doable-api']
        FROM jsonb_to_recordset($1::jsonb) AS new(trace_id text, started_at timestamptz, ended_at timestamptz, duration_ms int,
          workspace_id uuid, user_id uuid, project_id uuid, name text, status text, errors int, spans int)
        ON CONFLICT DO NOTHING";
    const SPANS: &str = "
        INSERT INTO spans (span_id, trace_id, parent_span_id, name, service, kind, started_at, ended_at, duration_ms, status_code,
          status_message, attributes, events, exception)
        SELECT span_id, trace_id, parent_span_id, name, service, kind, started_at, ended_at, duration_ms, status_code,
          status_message, attributes, events, exception
        FROM jsonb_populate_recordset(NULL::spans, $1::jsonb) ON CONFLICT DO NOTHING";
    let traces: Vec<_> = all
        .iter()
        .map(|one| {
            let text = |id: Option<Uuid>| id.map(|id| id.to_string());
            let errors = one.spans.iter().filter(|span| span["status_code"] == "ERROR").count();
            json!({
                "trace_id": one.trace, "started_at": one.started, "ended_at": one.started + TimeDelta::milliseconds(one.took),
                "duration_ms": one.took, "workspace_id": text(one.workspace), "user_id": text(one.user), "project_id": text(one.project),
                "name": one.name, "status": if one.failed { "error" } else { "ok" }, "errors": errors, "spans": one.spans.len(),
            })
        })
        .collect();
    let spans: Vec<_> = all.iter().flat_map(|one| &one.spans).collect();
    app.db.all(TRACES, params![crate::db::json(&traces.into())]).await?;
    app.db.all(SPANS, params![crate::db::json(&json!(spans))]).await?;
    Ok(())
}

/// Good ones are kept for a week, and others for a month.
pub async fn forget_old(app: &Shared) -> Result<(), Error> {
    for query in [
        "DELETE FROM trace_logs WHERE ts < now() - interval '7 days'",
        "DELETE FROM spans WHERE started_at < now() - interval '7 days'
           AND trace_id IN (SELECT trace_id FROM traces WHERE status = 'ok')",
        "DELETE FROM spans WHERE started_at < now() - interval '30 days'",
        "DELETE FROM traces WHERE started_at < now() - interval '30 days'",
    ] {
        app.db.all(query, &[]).await?;
    }
    Ok(())
}

/// Saves them, some at once, and deletes the old ones each day.
pub async fn work(app: Shared) {
    let Some(mut waiting) = app.spans.waiting.lock().take() else { return };
    if let Err(error) = refresh(&app).await {
        tracing::warn!("cannot see how much to write down: {error:#}");
    }
    let mut days = interval(Duration::from_secs(24 * 60 * 60));
    let mut all = Vec::new();
    loop {
        tokio::select! {
            count = waiting.recv_many(&mut all, 100) => {
                if count == 0 {
                    return;
                }
                if let Err(error) = save(&app, &all).await {
                    tracing::warn!("{count} traces are lost: {error:#}");
                }
                all.clear();
            }
            _ = days.tick() => if let Err(error) = forget_old(&app).await {
                tracing::warn!("cannot delete old traces: {error:#}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_closest_decides() {
        let spans = Spans::new(Level::Off, 0.0);
        assert!(spans.is_off());
        let (user, workspace) = (Uuid::new_v4(), Uuid::new_v4());
        let until = |hours| Utc::now() + TimeDelta::hours(hours);
        *spans.overrides.lock() = Arc::new(Overrides {
            users: [(user, (Level::Debug, until(1)))].into(),
            workspaces: [(workspace, (Level::Full, until(1))), (user, (Level::Full, until(-1)))].into(),
            routes: vec![(Regex::new("^GET /projects").unwrap(), (Level::Sampled, until(1)))],
        });
        assert!(!spans.is_off());
        let name = "GET /projects/{project}";
        assert_eq!(spans.decide(Some(user), Some(workspace), name), Level::Debug);
        assert_eq!(spans.decide(Some(workspace), Some(workspace), name), Level::Full);
        assert_eq!(spans.decide(None, Some(user), name), Level::Sampled, "it is over");
        assert_eq!(spans.decide(None, None, "GET /"), Level::Off);
        assert_eq!((spans.set(Level::Full), spans.level().name()), (Level::Off, "full"));
        assert_eq!(part("/projects/{project}/a", &format!("/projects/{user}/a"), "project"), Some(user));
        assert_eq!(part("/projects/{project}", "/projects/x", "project"), None);
    }
}
