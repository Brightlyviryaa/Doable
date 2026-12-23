//! What connected services can do: sending a message, adding a row. Most of it
//! is in npm packages, which a program in Node runs (see [`program`]). Who may
//! do it, with whose access, and what is written down about it is decided here.

mod own;
mod program;
mod watch;

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::time::timeout;
use uuid::Uuid;

use self::{
    program::{Event, Runner},
    watch::{Watch, Watched},
};
use crate::{
    App,
    integrations::{Owner, find, fresh},
    limits::{CHECK_KEY_TIMEOUT, LIST_TIMEOUT, MAX_MADE},
    params, spans,
};

pub struct Actions {
    pub runner: Runner,
    pub watch: Arc<Watch>,
    /// Of this API, for files that services make.
    pub address: String,
    /// What each service can do. That only changes with this program, and is
    /// some megabytes for all.
    known: Mutex<HashMap<&'static str, Arc<Vec<Value>>>>,
}

/// What somebody wants to have done.
pub struct Asked<'a> {
    pub service: &'a str,
    pub action: &'a str,
    pub props: &'a Value,
    /// Nobody, for visitors of an app.
    pub user: Option<Uuid>,
    pub workspace: &'a str,
    pub project: Option<Uuid>,
}

/// For comparing names: models write them in many ways.
fn fold(name: &str) -> String {
    name.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect()
}

/// The real name of an action, if one was meant.
fn resolve<'a>(known: &'a [Value], service: &str, wanted: &str) -> Option<&'a str> {
    let names = || known.iter().filter_map(|one| one["name"].as_str());
    let short = match (service, wanted.to_ascii_lowercase().as_str()) {
        ("elevenlabs", "tts" | "speak") => "elevenlabs-text-to-speech".to_owned(),
        ("elevenlabs", "stt" | "transcribe") => "elevenlabs-speech-to-text".to_owned(),
        _ => wanted.to_owned(),
    };
    let (folded, whole) = (fold(&short), fold(&format!("{service}{short}")));
    names()
        .find(|name| *name == wanted)
        .or_else(|| names().find(|name| fold(name) == folded))
        .or_else(|| names().find(|name| fold(name) == whole))
}

/// Those that are offered: the ones in the list of the service, unless most of
/// them have other names by now.
fn offered(one: &Value, known: &[Value]) -> Vec<Value> {
    let service = one["id"].as_str().unwrap_or_default();
    let own: Vec<String> = own::more(service).iter().filter_map(|one| one["name"].as_str().map(str::to_owned)).collect();
    let is_own = |action: &Value| own.iter().any(|name| action["name"] == **name);
    let listed: Vec<_> = one["actions"].as_array().into_iter().flatten().collect();
    let shown: Vec<_> = known.iter().filter(|action| !is_own(action) && listed.contains(&&action["name"])).collect();
    let few = shown.len() * 2 < listed.len();
    let shown = if few { known.iter().filter(|action| !is_own(action)).collect() } else { shown };
    let all = shown.into_iter().chain(known.iter().filter(|action| is_own(action)));
    all.map(|action| {
        let mut action = action.clone();
        let about = action["name"].as_str().map(|name| &one["actionOverrides"][name]["description"]);
        if let Some(about) = about.filter(|about| about.is_string()).cloned() {
            action["description"] = about;
        }
        action
    })
    .collect()
}

/// What the code of a service is given to sign in with.
fn signed_in(kind: &str, access: &Value) -> Value {
    match kind {
        "oauth2" => {
            let mut given = json!({ "access_token": access["access_token"] });
            for (name, value) in access["data"].as_object().into_iter().flatten() {
                given[name] = value.clone();
            }
            // Newer than what was given in the beginning.
            given["access_token"] = access["access_token"].clone();
            given
        }
        "secret_text" => secret(access).map_or_else(|| access.clone(), |secret| json!({ "secret_text": secret })),
        "custom_auth" => {
            let mut given = access.clone();
            if given.is_object() {
                given["props"] = access.clone();
            }
            given
        }
        "none" => Value::Null,
        _ => access.clone(),
    }
}

fn secret(access: &Value) -> Option<&str> {
    access.as_str().or_else(|| ["secret_text", "apiKey", "token", "auth"].iter().find_map(|name| access[*name].as_str()))
}

impl Actions {
    pub fn new(code: PathBuf, private: bool, address: String) -> Self {
        Self { runner: Runner::new(code, private), watch: Arc::default(), address, known: Mutex::default() }
    }

    /// All that a service can do, also what is not offered.
    async fn all(&self, service: &str) -> Result<(&'static Value, Arc<Vec<Value>>), String> {
        let one = find(service).ok_or_else(|| format!("Unknown integration: {service}"))?;
        if let Some(known) = self.known.lock().get(service) {
            return Ok((one, known.clone()));
        }
        let package = one["piecePackage"].as_str().unwrap_or_default();
        let list = async {
            let mut call = self.runner.ask(package, json!({ "do": "list" })).await?;
            loop {
                if let Event::Done(done) = call.next().await {
                    return done;
                }
            }
        };
        let found = timeout(LIST_TIMEOUT, list).await.unwrap_or_else(|_| Err("It took too long".into()))?;
        let mut found = match found {
            Value::Array(found) => found,
            _ => Vec::new(),
        };
        let own = own::more(service);
        found.retain(|action| own.iter().all(|one| one["name"] != action["name"]));
        found.extend(own);
        let found = Arc::new(found);
        if let Some(id) = one["id"].as_str() {
            self.known.lock().insert(id, found.clone());
        }
        Ok((one, found))
    }

    /// What a service can do, with what each action has to be given.
    pub async fn list(&self, service: &str) -> Result<Vec<Value>, String> {
        let (one, known) = self.all(service).await?;
        Ok(offered(one, &known))
    }

    /// Whether the service finds that access works, and why not. Nothing if it
    /// cannot tell.
    pub async fn check(&self, service: &str, access: &Value) -> Option<(bool, Option<String>)> {
        let one = find(service)?;
        let kind = one["authType"].as_str()?;
        let given = if kind == "secret_text" { secret(access)?.into() } else { access.clone() };
        let work = async {
            let question = json!({ "do": "check", "kind": kind, "given": given });
            let mut call = self.runner.ask(one["piecePackage"].as_str().unwrap_or_default(), question).await?;
            loop {
                if let Event::Done(done) = call.next().await {
                    return done;
                }
            }
        };
        let found = timeout(CHECK_KEY_TIMEOUT, work).await.ok()?.ok()?;
        Some((found["valid"].as_bool()?, found["error"].as_str().map(str::to_owned)))
    }
}

/// Does it. The answer says whether it worked, and is `{ success, output, error,
/// httpTraces }`.
pub async fn run(app: &App, asked: &Asked<'_>, limit: Duration) -> Value {
    let start = Instant::now();
    let text = |id: Uuid| id.to_string();
    let mut watched = app.actions.watch.start(asked.service, asked.action, asked.project.map(text), asked.user.map(text));
    let span = spans::Child::start(format!("{} {}", asked.service, asked.action), "internal");
    let done = timeout(limit, act(app, asked, &mut watched, limit)).await.unwrap_or_else(|_| Err("It took too long".into()));
    let error = done.as_ref().err().map(String::as_str);
    let traces = watched.end(error);
    span.end(json!({ "integration": asked.service, "action": asked.action }), error);
    note(app, asked, start.elapsed(), error).await;
    let mut answer = match &done {
        Ok(output) => json!({ "success": true, "output": output }),
        Err(error) => {
            tracing::warn!("{} {} failed after {:?}: {error}", asked.service, asked.action, start.elapsed());
            json!({ "success": false, "output": null, "error": error })
        }
    };
    if !traces.is_empty() {
        answer["httpTraces"] = traces.into();
    }
    answer
}

/// It must not stop what it is about.
async fn note(app: &App, asked: &Asked<'_>, took: Duration, error: Option<&str>) {
    const QUERY: &str = "
        INSERT INTO integration_usage_log (workspace_id, user_id, integration_id, action_name, success, duration_ms, error_message)
        VALUES ($1, $2, $3, $4, $5, $6, $7)";
    // There is nobody to write down for visitors of an app.
    let Some(user) = asked.user else { return };
    let error = error.map(|error| error.chars().take(2000).collect::<String>());
    let took = i64::try_from(took.as_millis()).unwrap_or(i64::MAX);
    let values = params![asked.workspace, user, asked.service, asked.action, error.is_none(), took, error];
    if let Err(error) = app.db.all(QUERY, values).await {
        tracing::warn!("cannot write down that {} was used: {error:#}", asked.service);
    }
}

async fn act(app: &App, asked: &Asked<'_>, watched: &mut Watched, limit: Duration) -> Result<Value, String> {
    watched.phase("piece_load");
    let (one, known) = app.actions.all(asked.service).await?;
    let Some(action) = resolve(&known, asked.service, asked.action) else {
        let names: Vec<_> = known.iter().filter_map(|one| one["name"].as_str()).collect();
        return Err(format!("Action '{}' not found in {}. Available: {}", asked.action, asked.service, names.join(", ")));
    };
    watched.phase("credential_lookup");
    let owner = Owner { user: asked.user, workspace: asked.workspace, project: asked.project };
    let access = fresh(app, one, &owner).await.map_err(|error| error.reason())?.filter(|access| !access.is_null());
    let kind = one["authType"].as_str().unwrap_or_default();
    if access.is_none() && kind != "none" {
        let name = one["displayName"].as_str().unwrap_or(asked.service);
        return Err(format!("Not connected to {name}. Please connect the integration first."));
    }
    let access = access.unwrap_or_default();
    watched.phase("action_run");
    if let Some(done) = own::run(app, asked, action, &access).await {
        return done;
    }
    let package = one["piecePackage"].as_str().unwrap_or_default();
    let project = asked.project.map_or_else(|| asked.workspace.to_owned(), |project| project.to_string());
    let mut question = json!({
        "do": "run", "action": action, "props": asked.props, "kind": kind, "auth": signed_in(kind, &access),
        "server": app.actions.address, "project": project,
    });
    if asked.service == "supabase" {
        question["headers"] = json!({ "apikey": access["apiKey"] });
    }
    let mut call = app.actions.runner.ask(package, question).await?;
    let work = async {
        loop {
            match call.next().await {
                Event::Done(done) => return done,
                Event::Http(said) => watched.http(&said),
                Event::Ask(wanted) => {
                    let found = help(app, &owner, &wanted).await;
                    call.reply(&wanted, found).await;
                }
            }
        }
    };
    // A little earlier than who waits for this, or nobody would notice.
    match timeout(limit.mul_f64(0.98), work).await {
        Ok(done) => done,
        Err(_) => {
            app.actions.runner.give_up(package, &call).await;
            Err("It took too long".into())
        }
    }
}

/// What the code of a service may ask for while it runs.
async fn help(app: &App, owner: &Owner<'_>, wanted: &Value) -> Result<Value, String> {
    let text = |name: &str| wanted[name].as_str().unwrap_or_default();
    // Of the user in all their workspaces, or of all in one.
    let key = match (wanted["scope"] == "FLOW", owner.user) {
        (true, Some(user)) => format!("flow:{user}:{}", text("key")),
        (true, None) => return Err("Nobody is signed in to keep this for".into()),
        (false, _) => format!("project:{}:{}", owner.workspace, text("key")),
    };
    let wrong = |error: rigo_common::db::Error| {
        tracing::warn!("a service cannot keep something: {error:#}");
        "It could not be saved or read".to_owned()
    };
    match text("what") {
        "put" => {
            const QUERY: &str = "
                INSERT INTO integration_store (scope_key, value, workspace_id, user_id, updated_at) VALUES ($1, $2, $3, $4, now())
                ON CONFLICT (scope_key) DO UPDATE SET value = EXCLUDED.value, updated_at = now()";
            let user = owner.user.ok_or("Nobody is signed in to keep this for")?;
            app.db.all(QUERY, params![key, crate::db::json(&wanted["value"]), owner.workspace, user]).await.map_err(wrong)?;
            Ok(Value::Null)
        }
        "get" => {
            let found = app.db.one("SELECT value FROM integration_store WHERE scope_key = $1", params![key]).await;
            Ok(found.map_err(wrong)?.map(|mut row| row["value"].take()).unwrap_or_default())
        }
        "delete" => {
            app.db.all("DELETE FROM integration_store WHERE scope_key = $1", params![key]).await.map_err(wrong)?;
            Ok(Value::Null)
        }
        "connection" => {
            let Some(one) = find(text("key")) else { return Ok(Value::Null) };
            let found = fresh(app, one, owner).await.map_err(|error| error.reason())?;
            Ok(found.unwrap_or_default())
        }
        "file" => {
            let content = STANDARD.decode(text("data")).map_err(|error| error.to_string())?;
            if content.len() > MAX_MADE {
                return Err("The file is too large".into());
            }
            own::keep(app, text("name"), &content).await.map(Value::from)
        }
        other => Err(format!("There is no {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_understood() {
        let known = [json!({ "name": "send_email" }), json!({ "name": "elevenlabs-text-to-speech" }), json!({ "name": "send-email" })];
        for (service, wanted, name) in [
            ("x", "send-email", Some("send-email")), ("x", "sendEmail", Some("send_email")), ("x", "nothing", None),
            ("elevenlabs", "text_to_speech", Some("elevenlabs-text-to-speech")), ("elevenlabs", "TTS", Some("elevenlabs-text-to-speech")),
            ("x", "tts", None),
        ] {
            assert_eq!(resolve(&known, service, wanted), name, "{wanted}");
        }
    }

    #[test]
    fn actions_with_other_names_are_offered_too() {
        let one = json!({ "id": "x", "actions": ["a", "b"], "actionOverrides": { "a": { "description": "Better" } } });
        let action = |name: &str| json!({ "name": name, "description": "Plain" });
        assert_eq!(offered(&one, &[action("a"), action("c")]), [json!({ "name": "a", "description": "Better" })]);
        assert_eq!(offered(&one, &[action("c"), action("d")]).len(), 2);
    }

    #[test]
    fn access_has_the_form_that_services_expect() {
        let saved = json!({ "access_token": "new", "data": { "access_token": "old", "team": 1 }, "client_secret": "s" });
        assert_eq!(signed_in("oauth2", &saved), json!({ "access_token": "new", "team": 1 }));
        assert_eq!(signed_in("secret_text", &json!({ "apiKey": "k" })), json!({ "secret_text": "k" }));
        assert_eq!(signed_in("custom_auth", &json!({ "a": 1 })), json!({ "a": 1, "props": { "a": 1 } }));
        assert_eq!(signed_in("none", &json!({})), Value::Null);
    }
}
