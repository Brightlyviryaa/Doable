//! The tools, and the Model Context Protocol around them.

use std::{sync::Arc, time::{Duration, Instant, SystemTime, UNIX_EPOCH}};

use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::Url;
use serde_json::{Value, json};
use tokio::{sync::Semaphore, time::timeout};

use crate::{
    jobs::{Job, Jobs, State},
    limits::{JOB_WAIT, MAX_QUESTION, MAX_TOKEN, MAX_URL, POLL_GAP, TEXT_TIMEOUT},
    people::{Active, People, Person},
    words::{Candidate, Failure, is_id, notebook_of},
    work::Work,
};

const VERSIONS: [&str; 5] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05", "2024-10-07"];
const TOOLS: &str = include_str!("../assets/tools.json");
const VIEW: &str = "ui://infographic/view.html";
const VIEW_TYPE: &str = "text/html;profile=mcp-app";

pub struct App {
    pub people: People,
    pub work: Arc<Work>,
    pub jobs: Arc<Jobs>,
    /// Where browsers reach this server.
    pub public: String,
    pub calls: Semaphore,
}

fn said(text: impl Into<String>) -> Value {
    json!({ "content": [{ "type": "text", "text": text.into() }] })
}

fn failed(text: impl Into<String>) -> Value {
    let mut answer = said(text);
    answer["isError"] = true.into();
    answer
}

/// Which of several notebooks. Doable shows `structuredContent` to the user and
/// asks again with the answer; others have the text.
fn which(found: &[Candidate]) -> Value {
    let title = |one: &Candidate| if one.title.is_empty() { "(untitled notebook)".to_owned() } else { one.title.clone() };
    let lines = found.iter().enumerate();
    let lines: Vec<_> = lines.map(|(at, one)| format!("{}. **{}** — notebook_id: `{}`", at + 1, title(one), one.notebook)).collect();
    let count = found.len();
    let mut answer = said(format!(
        "🔀 **This source already exists in {count} different notebooks.**\n\n{}\n\nSTOP here — do NOT guess or auto-pick one. \
         Ask the user which notebook they want to use (show them the titles above), and WAIT for their reply before doing \
         anything else. Once they answer, call this same tool again with the identical url and notebook_id set to the \
         notebookId of the one they chose.",
        lines.join("\n")
    ));
    let choices: Vec<_> = found.iter().map(|one| json!({ "label": title(one), "value": one.notebook })).collect();
    answer["structuredContent"] = json!({ "userInputRequest": {
        "kind": "notebook_disambiguation",
        "prompt": format!("This source is in {count} of your NotebookLM notebooks. Which one should I use?"),
        "choices": choices, "allowFreeform": false, "resubmit": { "param": "notebook_id" },
    } });
    answer["_meta"] = json!({ "status": "disambiguation_required" });
    answer
}

fn sign_in(person: Option<&Person>) -> Value {
    if let Some(person) = person {
        person.ask_to_sign_in();
    }
    let mut answer = failed(
        "🔐 **NotebookLM needs you to sign in again.**\n\nYour Google session isn't synced. Open the Doable Chrome extension, \
         make sure you're signed in to NotebookLM, and let it sync your cookies.\n\nSTOP here — do NOT retry on your own and do \
         NOT tell the user it simply failed. Ask the user to re-sync, WAIT for them to confirm, then call this same tool again \
         with the identical arguments.",
    );
    answer["structuredContent"] = json!({ "userInputRequest": {
        "kind": "reauth_required",
        "prompt": "NotebookLM isn't signed in. Open the Doable Chrome extension and sync your Google session, then hit Retry.",
        "choices": [{ "label": "I've synced — retry", "value": "retry" }, { "label": "Cancel", "value": "cancel" }],
        "allowFreeform": false, "cancelValue": "cancel",
    } });
    answer["_meta"] = json!({ "status": "reauth_required" });
    answer
}

fn again_or_new() -> Value {
    let mut answer = said(
        "🖼️ **An infographic already exists for this source.**\n\nSTOP here — do NOT decide on your own. Ask the user: do they \
         want to reuse the existing infographic, or generate a brand-new one? WAIT for their answer.\n\nOnce they answer, call \
         generate_infographic again with the same video_url and:\n- regenerate=false to reuse the existing infographic\n- \
         regenerate=true to generate a new one",
    );
    answer["structuredContent"] = json!({ "userInputRequest": {
        "kind": "infographic_confirmation",
        "prompt": "An infographic already exists for this video. Reuse the existing one, or generate a brand-new one?",
        "choices": [
            { "label": "Reuse existing infographic", "value": "false" },
            { "label": "Generate a brand-new one", "value": "true" },
        ],
        "allowFreeform": false, "resubmit": { "param": "regenerate", "type": "boolean" },
    } });
    answer["_meta"] = json!({ "status": "confirmation_required" });
    answer
}

fn told(failure: Failure, person: &Person) -> Value {
    match failure {
        Failure::SignIn => sign_in(Some(person)),
        Failure::Which(found) => which(&found),
        Failure::Other(why) => failed(format!("Error: {why}")),
    }
}

fn text<'a>(given: &'a Value, name: &str) -> Option<&'a str> {
    given[name].as_str().map(str::trim).filter(|text| !text.is_empty())
}

fn address<'a>(given: &'a Value, name: &str) -> Result<Option<&'a str>, String> {
    let Some(url) = text(given, name) else { return Ok(None) };
    let is_url = url.len() <= MAX_URL && Url::parse(url).is_ok_and(|url| matches!(url.scheme(), "http" | "https"));
    if is_url { Ok(Some(url)) } else { Err(format!("`{name}` must be the address of a video or a notebook")) }
}

fn id<'a>(given: &'a Value, name: &str) -> Result<Option<&'a str>, String> {
    match text(given, name) {
        Some(id) if !is_id(id) => Err(format!("`{name}` is not an id")),
        id => Ok(id),
    }
}

impl App {
    /// Answers a message, unless it needs none.
    pub async fn answer(self: &Arc<Self>, message: &Value) -> Option<Value> {
        let (id, method) = (message.get("id")?, message["method"].as_str()?);
        let params = &message["params"];
        let result = match method {
            "initialize" => {
                let asked = params["protocolVersion"].as_str().unwrap_or_default();
                let version = if VERSIONS.contains(&asked) { asked } else { VERSIONS[0] };
                Ok(json!({
                    "protocolVersion": version, "capabilities": { "tools": {}, "resources": {} },
                    "serverInfo": { "name": "NotebookLM", "version": env!("CARGO_PKG_VERSION") },
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => match serde_json::from_str::<Value>(TOOLS) {
                Ok(tools) => Ok(json!({ "tools": tools })),
                Err(_) => Err((-32603, "Internal error")),
            },
            "resources/list" => Ok(json!({ "resources": [{ "uri": VIEW, "name": VIEW, "mimeType": VIEW_TYPE }] })),
            "resources/read" if params["uri"] == VIEW => Ok(json!({ "contents": [
                { "uri": VIEW, "mimeType": VIEW_TYPE, "text": include_str!("../assets/view.html") },
            ] })),
            "resources/read" => Err((-32002, "Resource not found")),
            "tools/call" => match (params["name"].as_str(), self.calls.try_acquire()) {
                (None, _) => Err((-32602, "Invalid params: name is required")),
                (_, Err(_)) => Ok(failed("Too many people use NotebookLM now. Please try again.")),
                (Some(name), Ok(_place)) => Ok(self.call(name, &params["arguments"]).await),
            },
            _ => Err((-32601, "Method not found")),
        };
        Some(match result {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err((code, why)) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": why } }),
        })
    }

    async fn call(self: &Arc<Self>, tool: &str, given: &Value) -> Value {
        // Some models put the arguments one level too deep.
        let given = if given["inputSchema"].is_object() { &given["inputSchema"] } else { given };
        let name = text(given, "user_token").unwrap_or_default();
        // Without cookies there is nobody to ask Google for.
        let person = Some(name).filter(|name| name.len() <= MAX_TOKEN).and_then(|name| self.people.find(name));
        let answered = match tool {
            "get_active_notebook" => return Self::active(person.as_deref()),
            "check_infographic_status" => return self.check(given, name).await,
            "generate_summary" | "ask_question" | "list_sources" | "list_notebooks" | "generate_infographic" => {
                let Some(person) = person.as_ref().filter(|person| person.cookies().is_some()) else {
                    return sign_in(person.as_deref());
                };
                match tool {
                    "list_sources" => self.list_sources(person, given).await,
                    "list_notebooks" => self.list_notebooks(person).await,
                    "generate_infographic" => self.draw(person, given).await,
                    _ => self.talk(person, given, tool == "generate_summary").await,
                }
                .map_err(|failure| told(failure, person))
            }
            _ => return failed(format!("Unknown tool: {tool}")),
        };
        answered.unwrap_or_else(|failure| failure)
    }

    fn active(person: Option<&Person>) -> Value {
        let active = person.and_then(|person| person.active.lock().clone());
        let active = active.map(|active| json!({
            "notebookId": active.notebook, "url": active.url, "lastUsedAt": active.at, "sourceIds": active.sources,
        }));
        said(format!("{:#}", json!(active)))
    }

    fn used(person: &Person, url: &str, notebook: &str, sources: Option<Vec<String>>) {
        let at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_millis());
        let at = u64::try_from(at).unwrap_or_default();
        *person.active.lock() = Some(Active { url: url.into(), notebook: notebook.into(), sources, at });
    }

    async fn list_sources(&self, person: &Person, given: &Value) -> Result<Value, Failure> {
        let url = address(given, "url")?.unwrap_or_default();
        let notebook = notebook_of(url).ok_or("`url` must be the address of a NotebookLM notebook")?;
        let sources = self.work.sources(person, notebook).await?;
        Self::used(person, url, notebook, Some(sources.iter().map(|source| source.id.clone()).collect()));
        let lines = sources.iter().map(|source| {
            let link = source.url.as_deref().unwrap_or("#");
            format!("- **{}** ({})\n  Link: [Open]({link}) | ID: `{}`", source.title, source.kind(), source.id)
        });
        Ok(said(format!("📚 **Notebook Sources**\n\n{}", lines.collect::<Vec<_>>().join("\n\n"))))
    }

    async fn list_notebooks(&self, person: &Person) -> Result<Value, Failure> {
        let notebooks = self.work.notebooks(person).await?;
        let lines = notebooks.iter().map(|one| {
            let sources = one.sources.iter().map(|source| {
                let url = source.url.as_ref().map(|url| format!(" ({url})")).unwrap_or_default();
                format!("  - {}{url}", source.title)
            });
            let sources = Some(sources.collect::<Vec<_>>().join("\n")).filter(|lines| !lines.is_empty());
            let sources = sources.unwrap_or_else(|| "  (no sources)".into());
            format!("**{} {}** (`{}`)\n{sources}", one.emoji.as_deref().unwrap_or_default(), one.title, one.id)
        });
        let lines = lines.collect::<Vec<_>>().join("\n\n");
        Ok(said(format!("📓 **{} Notebook(s)**\n\n{lines}", notebooks.len())))
    }

    async fn talk(&self, person: &Arc<Person>, given: &Value, summary: bool) -> Result<Value, Failure> {
        let active = || person.active.lock().as_ref().map(|active| active.url.clone());
        let url = address(given, "url")?.map(str::to_owned).or_else(|| if summary { None } else { active() });
        let url = url.ok_or("No URL provided and no active notebook in session. Please provide a URL.")?;
        let question = if summary { Some("give me summary of the video") } else { text(given, "question") };
        let question = question.filter(|text| text.len() <= MAX_QUESTION).ok_or("`question` is missing or too long")?.to_owned();
        let source = id(given, "source_id")?.map(str::to_owned);
        let chosen = id(given, "notebook_id")?.map(str::to_owned);
        let (work, person, asked) = (self.work.clone(), person.clone(), question.clone());
        // Goes on when nobody waits any more, so that no notebook is left half made.
        let work = tokio::spawn(async move {
            let mut place = work.prepare(&person, &url, chosen.as_deref()).await?;
            Self::used(&person, &url, &place.notebook, None);
            if let Some(source) = source {
                place.source = source;
            }
            work.ask(&person, &place, &asked).await
        });
        let Ok(answer) = timeout(TEXT_TIMEOUT, work).await else {
            return Ok(said("⏳ **Taking longer than expected.**\n\nThe notebook is loaded. Please ask again in a moment — it \
                should be much faster then."));
        };
        let answer = answer.map_err(|_| "Something went wrong. Please try again.")??;
        Ok(said(if summary {
            format!("📝 **Summary Generated**\n\n{answer}")
        } else {
            format!("❓ **Question:** {question}\n\n💡 **Answer:**\n{answer}")
        }))
    }

    async fn draw(&self, person: &Arc<Person>, given: &Value) -> Result<Value, Failure> {
        let url = address(given, "video_url")?.ok_or("`video_url` is required")?.to_owned();
        let chosen = id(given, "notebook_id")?.map(str::to_owned);
        let new = given["regenerate"].as_bool();
        let job = match self.jobs.working(&person.name, &url) {
            Some(job) => job,
            None => {
                let (work, who, from) = (self.work.clone(), person.clone(), url.clone());
                let place = tokio::spawn(async move { work.prepare(&who, &from, chosen.as_deref()).await });
                let place = place.await.map_err(|_| "Something went wrong. Please try again.")??;
                Self::used(person, &url, &place.notebook, None);
                if new.is_none() && self.work.has_picture(person, &place.notebook).await? {
                    return Ok(again_or_new());
                }
                self.jobs.start(&self.work, person, &url, place, new == Some(true))?
            }
        };
        let state = job.wait(JOB_WAIT).await;
        *job.asked.lock() = Instant::now();
        Ok(self.about(&job, state).await)
    }

    async fn check(&self, given: &Value, name: &str) -> Value {
        let id = text(given, "job_id").unwrap_or_default();
        let Some(job) = self.jobs.find(id, name) else {
            return failed("❌ Job not found. Jobs expire 10 minutes after they end.");
        };
        let until = *job.asked.lock() + POLL_GAP;
        let state = job.wait(until.saturating_duration_since(Instant::now())).await;
        *job.asked.lock() = Instant::now();
        self.about(&job, state).await
    }

    async fn about(&self, job: &Job, state: State) -> Value {
        let about = |status: &str, time: Duration| json!({ "status": status, "job_id": job.id, "elapsed_s": time.as_secs() });
        match state {
            State::Working => said(about("processing", job.since.elapsed()).to_string()),
            State::SignIn => sign_in(None),
            State::Failed(why) => failed(format!("❌ Job failed: {why}")),
            State::Done(time) => {
                let Some(picture) = self.jobs.picture(&job.id).await else { return failed("❌ The picture is gone.") };
                let mut about = about("completed", time);
                about["image_url"] = format!("{}/infographic-image/{}", self.public, job.id).into();
                let mut answer = said(about.to_string());
                let picture = json!({ "type": "image", "data": STANDARD.encode(picture), "mimeType": "image/jpeg" });
                if let Some(content) = answer["content"].as_array_mut() {
                    content.push(picture);
                }
                answer
            }
        }
    }

    pub fn sweep(&self) {
        self.people.sweep();
        self.jobs.sweep();
    }
}
