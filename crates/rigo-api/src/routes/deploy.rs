//! Publishing projects. Node builds them; this starts it and says how it goes.

use std::{collections::HashMap, convert::Infallible, time::{Duration, Instant}};

use axum::{
    extract::{Path, Query, State},
    response::{IntoResponse, Sse, sse::{Event, KeepAlive}},
};
use serde_json::{Value, json};
use tokio::{sync::mpsc, time::timeout};
use uuid::Uuid;

use super::{check_project, community::execute, projects::{Found, find}, whole_number};
use crate::{
    Shared, activity,
    http::{Answer, Failure, Json, User, answer, data, fail, refuse},
    limits::{DEPLOY_TIMEOUT, LISTENER_TIMEOUT},
    params,
    published::Site,
};

type One = Path<String>;

/// Who may only look at a project cannot publish it.
async fn open(app: &Shared, id: &str, user: Uuid) -> Result<Found, Failure> {
    let found = find(app, id, user).await?;
    if found.can_edit() { Ok(found) } else { fail(403, "Viewers cannot publish projects") }
}

async fn in_progress(app: &Shared, project: Uuid) -> Result<Option<Value>, Failure> {
    const QUERY: &str = "
        SELECT id FROM deployments
        WHERE project_id = $1 AND status IN ('queued', 'building', 'deploying')
          AND created_at > now() - interval '30 minutes'
        ORDER BY created_at DESC LIMIT 1";
    Ok(app.db.one(QUERY, params![project]).await?.map(|mut row| row["id"].take()))
}

/// One time that a project is published.
struct Work {
    app: Shared,
    project: Uuid,
    user: Uuid,
    preview: bool,
    adapter: String,
    id: Uuid,
    start: Instant,
}

/// How it went: what to say about it, and why it did not work.
type Outcome = (Value, Option<(u16, &'static str)>);

/// Hears what happens, until they do not listen any more.
type Listener = Option<mpsc::Sender<(&'static str, Value)>>;

async fn tell(listener: &mut Listener, kind: &'static str, value: Value) {
    if let Some(sender) = listener
        && !matches!(timeout(LISTENER_TIMEOUT, sender.send((kind, value))).await, Ok(Ok(())))
    {
        *listener = None;
    }
}

impl Work {
    /// Only one at a time: they share a folder.
    async fn begin(app: Shared, id: &str, user: Uuid, preview: bool, adapter: &str) -> Result<Self, Failure> {
        let project = check_project(id)?;
        if !matches!(adapter, "doable-cloud" | "doable-path") {
            return fail(400, "Unknown deploy adapter");
        }
        let work = Self { project, user, preview, adapter: adapter.into(), id: Uuid::new_v4(), start: Instant::now(), app };
        const ADD: &str = "
            INSERT INTO deployments (id, project_id, environment, adapter, deployed_by)
            SELECT $1, $2, $3::text::deployment_environment, $4, $5 WHERE NOT EXISTS (
              SELECT 1 FROM deployments WHERE project_id = $2 AND status IN ('queued', 'building', 'deploying')
                AND created_at > now() - interval '30 minutes')";
        let mut client = work.app.db.pool().get().await?;
        let change = client.transaction().await?;
        execute(&change, "SELECT 1 FROM projects WHERE id = $1 FOR UPDATE", params![project]).await?;
        let added = execute(&change, ADD, params![work.id, project, work.environment(), &work.adapter, user]).await?;
        change.commit().await?;
        drop(client);
        if added == 0 {
            let busy = in_progress(&work.app, project).await?;
            let error = "A deployment is already in progress for this project";
            return refuse(409, json!({ "error": error, "deploymentId": busy }));
        }
        Ok(work)
    }

    fn environment(&self) -> &'static str {
        if self.preview { "preview" } else { "production" }
    }

    /// Goes on when nobody listens any more.
    async fn run(self, mut listener: Listener) -> Result<Outcome, Failure> {
        let body = json!({
            "projectId": self.project.to_string(), "userId": self.user.to_string(), "deploymentId": self.id.to_string(),
            "environment": self.environment(), "adapterName": self.adapter,
        });
        let build = async {
            let mut lines = self.app.gateway.listen("/internal/deploy", &self.app.internal_secret, &body).await?;
            while let Some(mut line) = lines.next().await? {
                if line["log"].is_string() {
                    if line["log"] == "Deploying...\n" {
                        tell(&mut listener, "status", json!({ "step": "deploying", "message": "Deploying..." })).await;
                    }
                    tell(&mut listener, "log", json!({ "text": line["log"].take() })).await;
                } else if line["result"].is_object() {
                    return Ok(line["result"].take());
                }
            }
            Err("The server stopped before it was published. Try again.".to_owned())
        };
        // What Node says about the build, for those who have the project open.
        let told = async {
            let ask = json!({ "do": "events", "project": self.project.to_string(), "after": null });
            if let Ok(mut lines) = self.app.gateway.listen("/internal/preview", &self.app.internal_secret, &ask).await {
                while let Ok(Some(mut event)) = lines.next().await {
                    if let Some(kind) = event["type"].as_str().map(str::to_owned) {
                        self.app.previews.events.tell(self.project, &kind, event["data"].take());
                    }
                }
            }
            std::future::pending().await
        };
        let build = async { tokio::select! { ended = build => ended, () = told => unreachable!("it has no end") } };
        let ended = timeout(DEPLOY_TIMEOUT, build).await.unwrap_or_else(|_| Err("It took too long".into()));
        let result = ended.unwrap_or_else(|why| json!({ "status": "failed", "error": why }));

        // What nobody ended, this does.
        const END: &str = "
            WITH ended AS (
              UPDATE deployments SET status = 'failed', error_message = $2, completed_at = now()
              WHERE id = $1 AND status IN ('queued', 'building', 'deploying'))
            SELECT url, build_log, build_time_ms, deploy_time_ms FROM deployments WHERE id = $1";
        let error = result["error"].as_str();
        let row = self.app.db.one(END, params![self.id, error.or(Some("Unknown error"))]).await?.unwrap_or_default();
        let mut said = json!({
            "deploymentId": self.id.to_string(), "url": row["url"], "status": result["status"],
            "buildTimeMs": row["build_time_ms"].as_i64().unwrap_or(0),
            "deployTimeMs": row["deploy_time_ms"].as_i64().unwrap_or(0),
            "durationMs": self.start.elapsed().as_millis() as u64,
        });
        if result["status"] == "live" {
            let url = row["url"].as_str().unwrap_or_default();
            let summary = format!("published {}to {url}", if self.preview { "preview " } else { "" });
            let more = json!({ "url": url, "environment": self.environment() });
            let project = self.project.to_string();
            if let Err(error) = activity::record_about(&self.app, &project, self.user, "publish", &summary, more).await {
                tracing::warn!("cannot write down that project {project} was published: {error:#}");
            }
            tell(&mut listener, "complete", said.clone()).await;
            tell(&mut listener, "done", json!({})).await;
            return Ok((said, None));
        }
        let code = &result["errorCode"];
        let why = match code.as_str() {
            Some("sites_dir_unwritable") => (503, "Publishing temporarily unavailable"),
            // Something is wrong with the project, not the server.
            Some("build_failed_compile") => (422, "Deployment failed"),
            _ => (500, "Deployment failed"),
        };
        if let Some(said) = said.as_object_mut() {
            said.retain(|name, _| !matches!(&**name, "url" | "status"));
            said.insert("buildLog".into(), row["build_log"].as_str().unwrap_or_default().into());
            said.insert("errorMessage".into(), error.unwrap_or("Unknown error").into());
            if code.is_string() {
                said.insert("errorCode".into(), code.clone());
            }
        }
        tell(&mut listener, "error", said.clone()).await;
        tell(&mut listener, "done", json!({})).await;
        Ok((said, Some(why)))
    }

    async fn answer(self) -> Answer {
        // In a task of its own, as who asked may not wait for it.
        match tokio::spawn(self.run(None)).await?? {
            (said, None) => data(said),
            (said, Some((status, error))) => {
                let mut body = json!({ "error": error, "data": said });
                if !said["errorCode"].is_null() {
                    body["errorCode"] = said["errorCode"].clone();
                }
                answer(status, body)
            }
        }
    }
}

/// What to publish, and where.
fn wanted(body: Json) -> Result<(bool, String), Failure> {
    let body = body.or_empty().value()?;
    let preview = match body["environment"].as_str() {
        None if body["environment"].is_null() => false,
        Some("production") => false,
        Some("preview") => true,
        _ => return fail(400, "The environment can be production or preview"),
    };
    Ok((preview, body["adapter"].as_str().unwrap_or("doable-cloud").to_owned()))
}

pub async fn deploy(State(app): State<Shared>, User(user): User, Path(id): One, body: Json) -> Answer {
    open(&app, &id, user).await?;
    let (preview, adapter) = wanted(body)?;
    Work::begin(app, &id, user, preview, &adapter).await?.answer().await
}

pub async fn publish(State(app): State<Shared>, User(user): User, Path(id): One, body: Json) -> Answer {
    open(&app, &id, user).await?;
    let (_, adapter) = wanted(body)?;
    Work::begin(app, &id, user, false, &adapter).await?.answer().await
}

pub async fn publish_preview(State(app): State<Shared>, User(user): User, Path(id): One, body: Json) -> Answer {
    open(&app, &id, user).await?;
    let (_, adapter) = wanted(body)?;
    Work::begin(app, &id, user, true, &adapter).await?.answer().await
}

/// The same, saying what happens while it does.
pub async fn stream(State(app): State<Shared>, User(user): User, Path(id): One, body: Json) -> Answer {
    open(&app, &id, user).await?;
    let (preview, adapter) = wanted(body)?;
    let work = Work::begin(app, &id, user, preview, &adapter).await?;
    let (sender, receiver) = mpsc::channel(16);
    tokio::spawn(async move {
        let mut listener = Some(sender);
        tell(&mut listener, "status", json!({ "step": "building", "message": "Starting build..." })).await;
        let last = listener.clone();
        if let Err(error) = work.run(listener).await {
            tracing::error!("publishing failed: {error:?}");
            let mut last = last;
            tell(&mut last, "error", json!({ "errorMessage": "Something went wrong" })).await;
            tell(&mut last, "done", json!({})).await;
        }
    });
    let events = futures_util::stream::unfold(receiver, |mut receiver| async {
        let (kind, value) = receiver.recv().await?;
        Some((Ok::<_, Infallible>(Event::default().event(kind).data(value.to_string())), receiver))
    });
    let events = Sse::new(events).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)));
    Ok(([("x-accel-buffering", "no")], events).into_response())
}

/// Its address stays its own, for the next time.
pub async fn unpublish(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    open(&app, &id, user).await?;
    let project = check_project(&id)?;
    let Some(site) = Site::find(&app, project).await? else { return fail(409, "Project is not published") };
    if let Some(busy) = in_progress(&app, project).await? {
        let error = "A deployment is in progress; wait for it to finish before unpublishing";
        return refuse(409, json!({ "error": error, "deploymentId": busy }));
    }
    let left = site.take_down(&app).await;
    const QUERY: &str = "
        WITH stopped AS (UPDATE project_runtime SET state = 'stopped', updated_at = now() WHERE project_id = $1)
        UPDATE projects SET published_url = NULL, status = 'draft', updated_at = now() WHERE id = $1";
    app.db.all(QUERY, params![project]).await?;
    let hosts = [false, true].map(|preview| app.sites.host(site.subdomain(), preview));
    let url = format!("https://{}", hosts[0]);
    let more = json!({ "previousUrl": url, "subdomain": site.subdomain() });
    activity::record_about(&app, &id, user, "unpublish", &format!("unpublished {url}"), more).await?;
    data(json!({
        "subdomain": site.subdomain(), "removedHostnames": hosts, "dnsError": left.dns, "filesError": left.files,
    }))
}

type Asked = Query<HashMap<String, String>>;

pub async fn status(State(app): State<Shared>, User(user): User, Path(id): One, Query(asked): Asked) -> Answer {
    let found = find(&app, &id, user).await?;
    const QUERY: &str = "
        SELECT * FROM deployments WHERE project_id = $1 AND environment::text = $2 AND status = 'live'
        ORDER BY created_at DESC LIMIT 1";
    let environment = asked.get("environment").map_or("production", String::as_str);
    let live = app.db.one(QUERY, params![check_project(&id)?, environment]).await?;
    let project = found.project;
    answer(200, json!({ "data": live, "publishedUrl": project["published_url"], "subdomain": project["subdomain"] }))
}

pub async fn history(State(app): State<Shared>, User(user): User, Path(id): One, Query(asked): Asked) -> Answer {
    find(&app, &id, user).await?;
    let number = |name: &str, usual: i64| {
        asked.get(name).and_then(|text| whole_number(text)).filter(|number| *number != 0).unwrap_or(usual)
    };
    let page = number("page", 1).clamp(1, i64::from(i32::MAX));
    let size = number("pageSize", 20).clamp(1, 100);
    let environment = asked.get("environment").filter(|name| !name.is_empty()).cloned();
    const COUNT: &str = "
        SELECT count(*)::int AS total FROM deployments
        WHERE project_id = $1 AND ($2::text IS NULL OR environment::text = $2)";
    const QUERY: &str = "
        SELECT * FROM deployments WHERE project_id = $1 AND ($2::text IS NULL OR environment::text = $2)
        ORDER BY created_at DESC, id LIMIT $3::bigint OFFSET $4::bigint";
    let project = check_project(&id)?;
    let total = app.db.one(COUNT, params![project, environment.clone()]).await?;
    let total = total.and_then(|row| row["total"].as_i64()).unwrap_or(0);
    let rows = app.db.all(QUERY, params![project, environment, size, (page - 1) * size]).await?;
    answer(200, json!({
        "data": rows,
        "pagination": { "total": total, "page": page, "pageSize": size, "totalPages": (total + size - 1) / size },
    }))
}

async fn find_one(app: &Shared, project: &str, id: &str) -> Result<Value, Failure> {
    const QUERY: &str = "SELECT * FROM deployments WHERE id = $1 AND project_id = $2";
    let found = match id.parse::<Uuid>() {
        Ok(id) => app.db.one(QUERY, params![id, check_project(project)?]).await?,
        Err(_) => None,
    };
    found.map_or_else(|| fail(404, "Deployment not found"), Ok)
}

pub async fn one(State(app): State<Shared>, User(user): User, Path((id, one)): Path<(String, String)>) -> Answer {
    find(&app, &id, user).await?;
    data(find_one(&app, &id, &one).await?)
}

/// Publishes again in place of a version. The files are those of now.
pub async fn roll_back(State(app): State<Shared>, User(user): User, Path((id, one)): Path<(String, String)>) -> Answer {
    open(&app, &id, user).await?;
    let target = find_one(&app, &id, &one).await?;
    if target["status"] != "live" && target["status"] != "rolled_back" {
        return fail(400, "Can only rollback to a previously successful deployment");
    }
    const LIVE: &str = "
        SELECT id FROM deployments WHERE project_id = $1 AND environment::text = $2 AND status = 'live'
        ORDER BY created_at DESC LIMIT 1";
    let environment = target["environment"].as_str().unwrap_or_default();
    let live = app.db.one(LIVE, params![check_project(&id)?, environment]).await?.map(|mut row| row["id"].take());
    let adapter = target["adapter"].as_str().unwrap_or_default();
    let work = Work::begin(app.clone(), &id, user, environment == "preview", adapter).await?;
    let (mut said, failed) = tokio::spawn(work.run(None)).await??;
    if failed.is_some() {
        return answer(500, json!({ "error": "Rollback deployment failed", "data": said }));
    }
    if let Some(live) = live {
        if live != target["id"] {
            const QUERY: &str = "UPDATE deployments SET status = 'rolled_back' WHERE id = $1";
            app.db.all(QUERY, params![live.as_str()]).await?;
        }
        said["rolledBackFrom"] = live;
    }
    said["rolledBackTo"] = target["id"].clone();
    data(said)
}
