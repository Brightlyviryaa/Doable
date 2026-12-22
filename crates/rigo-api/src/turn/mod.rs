//! What happens after someone writes to the AI: a turn. It goes on when the browser
//! leaves, and any number of browsers can follow it. There is one at a time in a
//! project.

mod asked;
pub mod attached;
mod broken;
mod connected;
mod doing;
mod guards;
pub mod plan;
pub mod rules;
mod run;
mod services;
mod skills;
mod speech;
pub mod shown;
pub mod tags;
mod told;
pub mod tools;
pub mod trace;
pub mod usage;
pub mod viewers;
pub mod words;

use std::{collections::HashMap, env::var, sync::Arc};

use parking_lot::Mutex;
use rigo_agent::{Policy, PolicyStore};
use rigo_common::db::Error;
use serde_json::{Value, json};
use tokio::{sync::watch, time::{sleep, timeout}};
use uuid::Uuid;

use crate::{
    App, Shared,
    limits::{MAX_TURNS, SHOWN_AGE, TURN_STOP},
    params,
};
use asked::Asked;
use shown::Shown;
use trace::Trace;

/// What someone wants of the AI.
#[derive(Default)]
pub struct Task {
    pub project: Uuid,
    pub workspace: String,
    pub user: Uuid,
    pub content: String,
    /// What the conversation shows instead of it.
    pub display: Option<String>,
    /// `agent`, `plan`, `visual-edit` or `chat`.
    pub mode: String,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub account: Option<String>,
    pub attachments: Vec<Value>,
    /// Files of the project that it is about.
    pub files: Vec<String>,
    /// An error in the preview that has to be repaired, with where it was. Then there
    /// is no message.
    pub error: Option<(String, String)>,
}

pub struct Running {
    pub id: Uuid,
    pub mode: String,
    pub shown: Arc<Shown>,
    pub trace: Trace,
    /// What tools want to know from the user.
    pub asked: Asked,
    stop: watch::Sender<bool>,
}

impl Running {
    pub fn stop(&self) {
        self.stop.send_replace(true);
    }

    pub fn is_stopped(&self) -> bool {
        *self.stop.borrow()
    }
}

pub struct Turns {
    running: Mutex<HashMap<Uuid, Arc<Running>>>,
    policies: Arc<PolicyStore>,
    /// Whether what is said is encrypted in the database.
    pub(crate) encrypt: bool,
    pub(crate) app_db: bool,
}

/// Why no turn was started.
#[derive(Debug, PartialEq)]
pub enum Refused {
    /// In this project.
    Working,
    /// In too many others.
    Full,
}

impl Turns {
    pub fn from_env() -> Self {
        let is = |name: &str, wanted: &str| var(name).is_ok_and(|value| value == wanted);
        Self::new(is("DOABLE_ENCRYPT_AI_MESSAGES", "1"), !is("DOABLE_APP_DB_ENABLED", "0"))
    }

    pub fn new(encrypt: bool, app_db: bool) -> Self {
        let policy = Policy { custom_tools_enabled: true, ..Policy::default() };
        let policies = Arc::new(PolicyStore::new(policy).expect("the usual policy is valid"));
        Self { running: Mutex::default(), policies, encrypt, app_db }
    }

    /// The turn of a project, also for a while after its end.
    pub fn last(&self, project: Uuid) -> Option<Arc<Running>> {
        self.running.lock().get(&project).cloned()
    }

    /// The turn that a project has now.
    pub fn now(&self, project: Uuid) -> Option<Arc<Running>> {
        self.last(project).filter(|running| !running.shown.is_finished())
    }

    /// The projects in which the AI works.
    pub fn all(&self) -> Vec<(Uuid, Arc<Running>)> {
        let running = self.running.lock();
        running.iter().filter(|(_, one)| !one.shown.is_finished()).map(|(id, one)| (*id, one.clone())).collect()
    }

    fn enter(&self, project: Uuid, running: &Arc<Running>) -> Result<(), (Refused, Option<Arc<Running>>)> {
        let mut all = self.running.lock();
        if let Some(before) = all.get(&project).filter(|before| !before.shown.is_finished()) {
            return Err((Refused::Working, Some(before.clone())));
        }
        if all.values().filter(|one| !one.shown.is_finished()).count() >= MAX_TURNS {
            return Err((Refused::Full, None));
        }
        // Those that ended are only for browsers that come back.
        while all.len() >= MAX_TURNS * 2 {
            let Some(old) = all.iter().find(|(_, one)| one.shown.is_finished()).map(|(id, _)| *id) else { break };
            all.remove(&old);
        }
        all.insert(project, running.clone());
        Ok(())
    }

    /// Stops what the AI does in a project, and waits until it has saved it.
    pub async fn stop(&self, project: Uuid) {
        if let Some(running) = self.now(project) {
            running.stop();
            let _ = timeout(TURN_STOP, running.shown.ended()).await;
        }
    }

    pub async fn stop_all(&self) {
        let all = self.all();
        all.iter().for_each(|(_, running)| running.stop());
        let ended = async {
            for (_, running) in all {
                running.shown.ended().await;
            }
        };
        let _ = timeout(TURN_STOP, ended).await;
    }
}

/// Lets a turn end, whatever happens in it.
struct End {
    app: Shared,
    project: Uuid,
    running: Arc<Running>,
}

impl Drop for End {
    fn drop(&mut self) {
        self.running.shown.finish();
        let (app, project, running) = (self.app.clone(), self.project, self.running.clone());
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                sleep(SHOWN_AGE).await;
                let mut all = app.turns.running.lock();
                if all.get(&project).is_some_and(|now| Arc::ptr_eq(now, &running)) {
                    all.remove(&project);
                }
            });
        }
    }
}

/// Starts it. One that was just stopped is waited for.
pub async fn start(app: &Shared, task: Task) -> Result<Arc<Running>, Refused> {
    let (asked, questions) = Asked::new();
    let running = Arc::new(Running {
        id: Uuid::new_v4(),
        mode: task.mode.clone(),
        shown: Arc::default(),
        trace: Trace::default(),
        asked,
        stop: watch::Sender::new(false),
    });
    if let Err((why, before)) = app.turns.enter(task.project, &running) {
        let Some(before) = before.filter(|before| before.is_stopped()) else { return Err(why) };
        let _ = timeout(TURN_STOP, before.shown.ended()).await;
        app.turns.enter(task.project, &running).map_err(|(why, _)| why)?;
    }
    let end = End { app: app.clone(), project: task.project, running: running.clone() };
    let (app, inside) = (app.clone(), running.clone());
    tokio::spawn(async move {
        run::run(&app, &inside, task, questions).await;
        drop(end);
    });
    Ok(running)
}

/// Closes what was open when this program stopped the last time.
pub async fn clean_up(app: &App) -> Result<(), Error> {
    const QUERY: &str = "
        WITH old AS (DELETE FROM ai_active_streams)
        UPDATE chat_traces SET status = 'aborted', turn_ended_at = now(),
          error_message = coalesce(error_message, 'Interrupted by API restart')
        WHERE status = 'streaming' AND created_at < now() - interval '5 minutes'";
    app.db.all(QUERY, &[]).await?;
    Ok(())
}

/// Has the runtime forget the conversations of a project. They are on its disk.
pub async fn forget(app: &Shared, project: Uuid) {
    app.turns.stop(project).await;
    const QUERY: &str = "
        WITH had AS (SELECT id, copilot_session_id AS session FROM ai_sessions
          WHERE project_id = $1 AND copilot_session_id IS NOT NULL FOR UPDATE)
        UPDATE ai_sessions SET copilot_session_id = NULL FROM had WHERE ai_sessions.id = had.id RETURNING session";
    let sessions = match app.db.all(QUERY, params![project]).await {
        Ok(sessions) => sessions,
        Err(error) => return tracing::error!("the AI may remember project {project}: {error:#}"),
    };
    let ids: Vec<_> = sessions.iter().filter_map(|row| row["session"].as_str().map(str::to_owned)).collect();
    if ids.is_empty() {
        return;
    }
    let app = app.clone();
    tokio::spawn(async move {
        let gone = async {
            // Any engine will do: they share a folder.
            let engine = match app.ai.engines.running(&project.to_string()) {
                Some(engine) => engine,
                None => app.ai.engines.get("ask", None).await?,
            };
            for id in &ids {
                engine.delete_session(id).await?;
            }
            Ok::<_, rigo_agent::Error>(())
        };
        if let Err(error) = gone.await {
            tracing::warn!("a conversation of project {project} stays on the disk: {error}");
        }
    });
}

/// What a page that shows a turn is told of it.
pub fn status(running: Option<&Arc<Running>>) -> Value {
    match running {
        Some(running) => json!({
            "streaming": true, "messageId": running.id.to_string(),
            "startedAt": crate::db::iso(running.trace.began()),
        }),
        None => json!({ "streaming": false }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one() -> Arc<Running> {
        Arc::new(Running {
            id: Uuid::new_v4(), mode: "agent".into(), shown: Arc::default(), trace: Trace::default(),
            asked: Asked::new().0, stop: watch::Sender::new(false),
        })
    }

    #[test]
    fn there_is_one_turn_at_a_time_in_a_project() {
        let turns = Turns::new(false, true);
        let (project, first) = (Uuid::new_v4(), one());
        turns.enter(project, &first).ok().unwrap();
        assert!(matches!(turns.enter(project, &one()), Err((Refused::Working, Some(_)))));
        first.shown.finish();
        assert!(turns.now(project).is_none() && turns.last(project).is_some());
        turns.enter(project, &one()).ok().unwrap();
        for _ in 1..MAX_TURNS {
            turns.enter(Uuid::new_v4(), &one()).ok().unwrap();
        }
        assert!(matches!(turns.enter(Uuid::new_v4(), &one()), Err((Refused::Full, None))));
        turns.all().iter().for_each(|(_, one)| one.shown.finish());
        for _ in 0..MAX_TURNS * 4 {
            let one = one();
            turns.enter(Uuid::new_v4(), &one).ok().unwrap();
            one.shown.finish();
        }
        assert!(turns.running.lock().len() <= MAX_TURNS * 2);
    }
}
