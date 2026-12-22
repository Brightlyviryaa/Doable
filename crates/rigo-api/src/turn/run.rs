//! One turn, from the message to its commit.

use std::{
    collections::HashMap,
    env::var,
    pin::pin,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

use rigo_agent::{Attachment, Error, Event, Lease, Mode, Sandbox, Session, SessionConfig};
use serde_json::{Value, json};
use tokio::{
    fs,
    sync::watch,
    time::{MissedTickBehavior, interval, sleep, timeout},
};
use uuid::Uuid;

use super::{
    broken,
    doing::Doing,
    guards::Place,
    Running, Task,
    attached::{Attached, attached},
    plan,
    rules::{self, Next, Rounds},
    skills::Skills,
    speech::{Pieces, Speech},
    told::{self, About},
    tools::{self, Results},
    usage::{Payer, Usage},
    viewers,
    words::{self, text_of},
};
use crate::{
    Shared, context,
    credits,
    engine::{Wish, engine_for},
    gateway::Lines,
    gemini::{Busy, now},
    git,
    http::Failure,
    integrations,
    limits::{MAX_TURN_SAID, TURN_TIMEOUT},
    live::Room,
    params,
    routes::previews,
};

const REPAIRS: usize = 3;
const NO_TOOLS: &str = "Selected model does not support tool calling. Choose a model with tool calling enabled in AI \
Settings.";
const NO_AI: &str = "AI is not configured for this workspace/user. Connect a GitHub Copilot account or add a custom \
provider key in Settings > AI.";

/// How long the AI may show nothing at all: `CHAT_THINKING_LOOP_ABORT_MS`.
static PATIENCE: LazyLock<Option<Duration>> = LazyLock::new(|| {
    let given = var("CHAT_THINKING_LOOP_ABORT_MS").ok().and_then(|given| given.trim().parse().ok());
    Some(Duration::from_millis(given.unwrap_or(180_000))).filter(|patience| !patience.is_zero())
});

/// Why a turn ended early.
enum Halt {
    /// The user wants that.
    Stopped,
    /// With what to say about it.
    Failed(String),
}

impl From<Failure> for Halt {
    fn from(failure: Failure) -> Self {
        if let Failure::Internal(error) = &failure {
            tracing::error!("a turn of the AI failed: {error}");
        }
        Self::Failed("Something went wrong on the server. Please try again.".into())
    }
}

impl From<rigo_common::db::Error> for Halt {
    fn from(error: rigo_common::db::Error) -> Self {
        Failure::from(error).into()
    }
}

impl From<Error> for Halt {
    fn from(error: Error) -> Self {
        let why = "Ensure you have a GitHub Copilot subscription or configure BYOK in settings.";
        Self::Failed(match error {
            Error::Busy => error.to_string(),
            _ => format!("Copilot SDK error: {}. {why}", words::clean(&error.to_string())),
        })
    }
}

struct Work<'a> {
    app: &'a Shared,
    running: &'a Arc<Running>,
    task: Task,
    project: String,
    /// The id of the turn, as the browser knows it.
    id: String,
    room: Room,
    payer: Payer,
    usage: Usage,
    /// The conversation in the database, and the runtime's id of it.
    conversation: String,
    remembered: Option<String>,
    /// The answer in the database.
    answer: Option<String>,
    speech: Speech,
    /// All tools that were used, each once with the same arguments.
    calls: Vec<(String, Value)>,
    /// Those that run now.
    open: HashMap<String, (String, Value)>,
    results: Results,
    config: SessionConfig,
    token: Option<String>,
    session: Option<(Arc<Session>, Lease)>,
    /// What Node says while the turn lasts.
    lines: Option<Lines>,
    prompt: String,
    files: Vec<Attachment>,
    /// Kept for as long as the AI may look at its pictures.
    attached: Attached,
    /// Whether the user has to do something first.
    waits: bool,
    /// What went wrong in this round.
    error: Option<String>,
    /// Whether that was already said.
    told: bool,
    version: Option<String>,
    shown_at: Instant,
    heard_at: Instant,
    saved: usize,
    traced_at: Instant,
}

/// The color of somebody in a chat is always the same.
fn color(user: &str) -> &'static str {
    const COLORS: [&str; 16] = [
        "#E57373", "#F06292", "#BA68C8", "#9575CD", "#7986CB", "#64B5F6", "#4FC3F7", "#4DD0E1", "#4DB6AC", "#81C784",
        "#AED581", "#FFD54F", "#FFB74D", "#FF8A65", "#A1887F", "#90A4AE",
    ];
    let hash = user.bytes().fold(0_i32, |hash, byte| hash.wrapping_mul(31).wrapping_add(byte.into()));
    COLORS[hash.unsigned_abs() as usize % COLORS.len()]
}

/// What the user sees while nothing happens.
fn patience(silent: Duration, deck: bool, doing: Option<&str>, busy: Option<&Busy>) -> String {
    let silent = silent.as_secs();
    if deck {
        return match silent {
            0..15 => "Designing slide layouts…",
            15..45 => "Crafting slide content and styling…",
            45..120 => "Building detailed presentation — this may take a couple of minutes…",
            120..240 => "Finishing up your presentation — creating interactive slides…",
            _ => "Almost done — finalizing your presentation deck…",
        }
        .into();
    }
    if let Some(busy) = busy.filter(|_| silent >= 30) {
        let wait = busy.next.saturating_sub(now()).div_ceil(1000);
        let error: String = busy.error.chars().take(200).collect();
        return format!(
            "⚠️ Provider error ({}): {error}\n\nRetrying in {wait}s… (attempt {}/{})",
            busy.status, busy.attempt, Busy::TRIES
        );
    }
    match (silent, doing) {
        (..15, Some(doing)) => format!("Working on {doing}…"),
        (..15, None) => "Thinking…".into(),
        (..60, Some(doing)) => format!("Still working on {doing}…"),
        (..30, None) => "Still thinking…".into(),
        (..60, None) => "Generating content — complex requests take a moment…".into(),
        _ => "Waiting for AI provider response…".into(),
    }
}

/// The next thing Node says. Waits forever when there is nothing more.
async fn note(lines: &mut Option<Lines>) -> Value {
    if let Some(open) = lines {
        if let Ok(Some(line)) = open.next().await {
            return line;
        }
        *lines = None;
    }
    std::future::pending().await
}

async fn stopped(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|stop| *stop).await;
}

pub async fn run(app: &Shared, running: &Arc<Running>, task: Task) {
    let user = task.user.to_string();
    let project = task.project.to_string();
    let mut work = Work {
        app,
        running,
        id: running.id.to_string(),
        room: app.live.room(&project, &user),
        payer: Payer {
            user: task.user,
            workspace: task.workspace.clone(),
            project: task.project,
            mode: task.mode.clone(),
            how: "copilot",
            label: "GitHub Copilot".into(),
            provider: None,
        },
        usage: Usage::default(),
        conversation: String::new(),
        remembered: None,
        answer: None,
        speech: Speech::default(),
        calls: Vec::new(),
        open: HashMap::new(),
        results: Results::default(),
        config: SessionConfig::default(),
        token: None,
        session: None,
        lines: None,
        prompt: task.content.clone(),
        files: Vec::new(),
        attached: Attached::default(),
        waits: false,
        error: None,
        told: false,
        version: None,
        shown_at: Instant::now(),
        heard_at: Instant::now(),
        saved: 0,
        traced_at: Instant::now(),
        project,
        task,
    };
    let outcome = match timeout(TURN_TIMEOUT, work.go()).await {
        Ok(outcome) => outcome,
        Err(_) => Err(Halt::Failed("The AI took too long, so it was stopped.".into())),
    };
    work.finish(outcome).await;
}

impl Work<'_> {
    fn show(&mut self, kind: &str, data: Value) {
        match kind {
            "tool_call" | "tool_result" => {
                self.room.say(json!({ "type": "ai:tool-event", "messageId": self.id, "event": kind, "data": data }));
            }
            "auto_fix_complete" => {
                self.room.say(json!({ "type": "ai:status", "messageId": self.id, "data": data }));
            }
            "error" => {
                self.running.trace.error(data.as_str().unwrap_or_default(), "turn");
                self.room.say(json!({ "type": "ai:error", "messageId": self.id, "error": data }));
            }
            _ => {}
        }
        self.running.shown.push(kind, &data);
        self.shown_at = Instant::now();
    }

    fn status(&mut self, phase: &str, message: &str) {
        self.show("status", json!({ "phase": phase, "message": message }));
    }

    fn think(&mut self, text: &str) {
        self.show("thinking", text.into());
    }

    fn pieces(&mut self, pieces: Pieces) {
        for (kind, text) in pieces {
            let text = if kind == "thinking" { words::local(&text).into_owned() } else { words::clean(&text) };
            if text.is_empty() {
                continue;
            }
            if kind == "thinking" {
                self.running.trace.thought(&text);
            } else {
                self.running.trace.said(&text);
            }
            self.room.say(match kind {
                "tool_delta" => json!({ "type": "ai:tool-delta", "chunk": text, "messageId": self.id }),
                _ => json!({
                    "type": "ai:stream-chunk", "chunk": text, "messageId": self.id, "isThinking": kind == "thinking",
                }),
            });
            self.show(kind, text.into());
        }
    }

    async fn go(&mut self) -> Result<(), Halt> {
        let mut stop = self.running.stop.subscribe();
        self.begin().await?;
        tokio::select! {
            ready = self.prepare() => ready?,
            () = stopped(&mut stop) => return Err(Halt::Stopped),
        }
        let (prompt, files) = (self.prompt.clone(), self.files.clone());
        self.say(&prompt, files.clone()).await?;
        if self.task.error.is_none() {
            self.go_on(&prompt, files).await?;
        }
        self.repair().await
    }

    /// Finds or makes the conversation, and saves the message in it.
    async fn begin(&mut self) -> Result<(), Halt> {
        // An edit in the preview is one more message to the same AI.
        let mode = if self.task.mode == "visual-edit" { "agent" } else { &self.task.mode };
        const FIND: &str = "
            WITH old AS (SELECT id, copilot_session_id FROM ai_sessions WHERE project_id = $1
                ORDER BY created_at DESC LIMIT 1),
              new AS (INSERT INTO ai_sessions (project_id, user_id, workspace_id, mode)
                SELECT $1, $2, $3, $4 WHERE NOT EXISTS (SELECT FROM old) RETURNING id, copilot_session_id)
            SELECT * FROM old UNION ALL SELECT * FROM new";
        let values = params![&self.project, self.task.user.to_string(), &self.task.workspace, mode];
        let row = self.app.db.one(FIND, values).await?.unwrap_or_default();
        self.conversation = row["id"].as_str().unwrap_or_default().into();
        self.remembered = row["copilot_session_id"].as_str().filter(|id| !id.is_empty()).map(str::to_owned);
        self.running.trace.session(&self.conversation);
        if self.task.error.is_some() {
            return Ok(());
        }
        self.think("Preparing workspace...");

        let user = self.task.user.to_string();
        let attached = self.task.attachments.iter().map(|one| {
            let known = ["type", "name", "mimeType", "fileType", "size"].iter().filter(|name| !one[**name].is_null());
            known.map(|name| ((*name).to_owned(), one[*name].clone())).collect::<Value>()
        });
        const ASK: &str = "
            INSERT INTO ai_messages (session_id, role, content, encrypted_content, sent_by_user_id, display_name,
              user_color, attachments)
            SELECT $1, 'user', CASE WHEN $7 THEN NULL ELSE $2 END,
              CASE WHEN $7 THEN pgp_sym_encrypt($2, $6)::text END, u.id, coalesce(u.display_name, ''), $4, $5
            FROM users u WHERE u.id = $3 RETURNING display_name";
        let text = self.task.display.as_deref().unwrap_or(&self.task.content);
        let (secret, encrypt) = (&self.app.ai.passphrase, self.app.turns.encrypt);
        let values = params![
            &self.conversation, text, self.task.user, color(&user), crate::db::json(&attached.collect()), secret, encrypt,
        ];
        let asked = self.app.db.one(ASK, values).await?.unwrap_or_default();
        const ANSWER: &str = "
            INSERT INTO ai_messages (session_id, role, content, encrypted_content, created_at)
            VALUES ($1, 'assistant', CASE WHEN $3 THEN NULL ELSE '' END,
              CASE WHEN $3 THEN pgp_sym_encrypt('', $2)::text END, clock_timestamp()) RETURNING id";
        let row = self.app.db.one(ANSWER, params![&self.conversation, secret, encrypt]).await?.unwrap_or_default();
        self.answer = row["id"].as_str().map(str::to_owned);
        if let Some(answer) = &self.answer {
            self.running.trace.message(answer);
        }
        let start: String = self.task.content.chars().take(200).collect();
        self.room.say(json!({
            "type": "ai:message-sent", "userId": user, "displayName": asked["display_name"], "content": start,
            "messageId": self.id,
        }));
        Ok(())
    }

    /// Does something that takes long, and says for how long it does.
    async fn wait<T>(&mut self, phase: &str, about: &str, work: impl Future<Output = T>) -> (T, u64) {
        let start = Instant::now();
        let mut work = pin!(work);
        loop {
            tokio::select! {
                done = &mut work => return (done, start.elapsed().as_secs()),
                () = sleep(Duration::from_secs(3)) => {
                    self.status(phase, &format!("{about} ({}s)", start.elapsed().as_secs()));
                }
            }
        }
    }

    /// Makes the project so that its preview runs.
    async fn scaffold(&mut self) -> Result<(), Halt> {
        let (app, id) = (self.app, self.task.project);
        let folder = app.projects.join(&self.project);
        let new = !fs::try_exists(folder.join("package.json")).await.unwrap_or(false);
        if new {
            self.status("scaffolding", "Creating project files...");
            self.think("Creating project scaffold...");
            previews::fill(app, id).await?;
        }
        // So that what the AI changes is a version of its own.
        let made = {
            let _alone = git::change(&self.project).await;
            git::Repository::ensure(&folder).await.err()
        };
        if let Some(error) = made {
            tracing::warn!("project {id} has no versions: {error}");
        }
        if previews::address(app, id).await?.is_some() {
            return Ok(());
        }
        let (phase, about) = if new {
            self.status("scaffolding", "Installing dependencies...");
            self.think(" Installing dependencies...");
            ("scaffolding", "Downloading and linking packages…")
        } else {
            self.status("dev-server", "Starting dev server...");
            self.think(" Starting dev server...");
            ("dev-server", "Compiling project…")
        };
        let start = json!({ "do": "start", "project": self.project, "user": self.task.user.to_string() });
        match self.wait(phase, about, previews::node(app, start)).await {
            (Ok(_), took) => {
                self.status("dev-server", &format!("Dev server ready ({took}s)"));
                self.think(&format!(" ready ({took}s)\n"));
            }
            (Err(why), _) => {
                let why: String = why.chars().take(240).collect();
                let message = format!("Dev server failed to start: {why}");
                self.show("status", json!({ "phase": "dev-server", "message": message, "error": true }));
                self.think(&format!(" failed: {why}\n"));
            }
        }
        Ok(())
    }

    /// Which AI answers.
    async fn choose(&mut self) -> Result<(), Halt> {
        let (app, task) = (self.app, &self.task);
        let workspace = Uuid::parse_str(&task.workspace).map_err(|error| Halt::Failed(error.to_string()))?;
        let wish = Wish {
            provider: task.provider.as_deref(),
            account: task.account.as_deref(),
            model: task.model.as_deref(),
        };
        let chosen = engine_for(app, workspace, Some(task.user), wish).await?;
        if chosen.is_none() {
            if let Some(model) = &chosen.model {
                return Err(Halt::Failed(format!(
                    "No AI provider configured for the selected model \"{model}\". Open AI Settings and pick a model from a \
                     connected provider."
                )));
            }
            const OWNER: &str = "SELECT id FROM workspaces WHERE id = $1 AND owner_id = $2";
            // On a developer's machine, Copilot may be signed in by itself.
            if app.production || app.db.one(OWNER, params![workspace, task.user]).await?.is_none() {
                return Err(Halt::Failed(NO_AI.into()));
            }
        }
        if let (Some(id), Some(model), true) = (&chosen.id, &chosen.model, chosen.provider.is_some()) {
            const TOOLS: &str = "
                SELECT supports_tools FROM ai_provider_models WHERE provider_id = $1 AND model_id = $2
                ORDER BY created_at DESC LIMIT 1";
            if app.db.one(TOOLS, params![id, model]).await?.is_some_and(|row| row["supports_tools"] == false) {
                return Err(Halt::Failed(NO_TOOLS.into()));
            }
        }
        if chosen.provider.is_some() {
            self.payer.how = "byok";
            self.payer.label = chosen.provider.as_ref().and_then(|row| row["provider_type"].as_str()).unwrap_or("byok").into();
            self.payer.provider = chosen.id.clone();
        }
        let trace = &self.running.trace;
        trace.model(chosen.model.as_deref());
        trace.note("config_resolved", &json!({
            "model": chosen.model, "provider": chosen.provider.as_ref().map(|row| &row["provider_type"]),
            "githubTokenPresent": chosen.token.is_some(),
        }));
        self.usage.model = chosen.model.clone().unwrap_or_default();
        self.config.provider = chosen.provider().map(|provider| app.gemini.lead(provider, &self.id));
        self.config.model = chosen.model;
        self.token = chosen.token;
        Ok(())
    }

    async fn prepare(&mut self) -> Result<(), Halt> {
        let app = self.app;
        let root = app.projects.join(&self.project);
        if let Some((error, about)) = &self.task.error {
            self.prompt = rules::repair(error, about);
            self.show("status", json!({
                "phase": "fixing", "message": "Found an error — fixing it automatically...", "attempt": 1,
            }));
        } else {
            self.scaffold().await?;
            self.think(" Connecting to AI model...\n");
        }
        self.status("thinking", "Connecting to AI...");
        self.choose().await?;

        if !self.task.attachments.is_empty() {
            let names = self.task.attachments.iter().map(|one| one["name"].as_str().unwrap_or("file"));
            self.status("thinking", &format!("Analyzing {}...", names.collect::<Vec<_>>().join(", ")));
        }
        let asked = json!({
            "project": self.project, "workspace": self.task.workspace, "user": self.task.user.to_string(),
        });
        let node = async {
            let mut lines = app.gateway.listen("/internal/turn/open", &app.internal_secret, &asked).await?;
            let first = lines.next().await?.ok_or("The connection to the Node API ended")?;
            match first["error"].as_str() {
                Some(error) => Err(error.to_owned()),
                None => Ok((lines, first)),
            }
        };
        let (lines, ready) = node.await.map_err(|error| {
            tracing::error!("project {} has no tools: {error}", self.project);
            Halt::Failed(format!("The AI could not be prepared: {}", words::clean(&error)))
        })?;
        self.lines = Some(lines);

        let trace = &self.running.trace;
        trace.push("user_message", json!({ "prompt": self.prompt, "length": self.prompt.chars().count() }));
        let place = Place { project: self.task.project, workspace: self.task.workspace.clone(), user: self.task.user };
        let doing = Doing::new(app, place).await?;
        let mut all = doing.listed(app).await?;
        all.extend(ready["tools"].as_array().into_iter().flatten().filter(|tool| {
            tool["name"].as_str().is_some_and(|name| !Doing::has(name))
        }).cloned());
        let tools = told::tools(app, &self.task.mode, &all).await?;
        let names: Vec<_> = tools.iter().map(|tool| &tool["name"]).collect();
        trace.push("tool_manifest", json!({
            "mode": self.task.mode, "totalToolCount": all.len(),
            "filteredToolCount": names.len(), "tools": names,
        }));
        // After `/open`, which asks new MCP servers what they can do.
        let about = About {
            mode: &self.task.mode, project: self.task.project, workspace: &self.task.workspace, user: self.task.user,
        };
        let runs = previews::address(app, self.task.project).await?.is_some();
        self.config.system_prompt = Some(about.tell(app, &root, runs).await?);
        let skills = Skills::find(app, &self.task.workspace, self.task.project, self.task.user).await?;
        if self.task.error.is_none() {
            let prompt = skills.asked(&self.prompt).unwrap_or_else(|| self.prompt.clone());
            self.attached = attached(&app.program, &self.task.attachments, &prompt).await;
            self.prompt = self.attached.prompt.clone();
        }
        self.config.skills = skills.folders;
        let file = |path: String, name: Option<String>| Attachment::File {
            path: path.into(), display_name: name, line_range: None,
        };
        for name in &self.task.files {
            if let Some(path) = crate::files::inside(&root, name) {
                self.files.push(file(path.to_string_lossy().into_owned(), Some(name.clone())));
            }
        }
        self.files.extend(self.attached.pictures.iter().map(|(path, name)| file(path.clone(), Some(name.clone()))));
        let running = Arc::downgrade(self.running);
        let audit = Arc::new(move |entry| {
            if let Some(running) = running.upgrade() {
                running.trace.note("sandbox.decision", &json!(entry));
            }
        });
        let user = self.task.user.to_string();
        let turn = ready["turn"].as_str().unwrap_or_default();
        let stop = self.running.stop.subscribe();
        self.config.tools = tools::tools(app, doing, turn, &tools, &self.results, &stop);
        self.config.sandbox = Some(Arc::new(Sandbox::new(user, &root, app.turns.policies.clone(), Some(audit))));
        self.config.directory = Some(root);
        self.config.app_db = app.turns.app_db;
        self.connect().await
    }

    /// Takes up the conversation, or begins one.
    async fn connect(&mut self) -> Result<(), Halt> {
        if self.remembered.is_none() {
            self.status("connecting", "Connecting to AI...");
        }
        let (config, old) = (&self.config, &self.remembered);
        let open = |lease: Lease| {
            let (config, old) = (config.clone(), old.clone());
            async move {
                if let Some(id) = old {
                    match lease.resume_session(&id, config.clone()).await {
                        Err(error) if error.is_auth() || matches!(error, Error::Busy) => return Err(error),
                        Err(error) => tracing::info!("the AI begins a new conversation: {error}"),
                        found => return found,
                    }
                }
                lease.create_session(config).await
            }
        };
        let engines = &self.app.ai.engines;
        let (session, lease) = engines.with_retry(&self.project, self.token.as_deref(), open).await?;
        session.set_mode(if self.task.mode == "plan" { Mode::Plan } else { Mode::Interactive }).await?;
        let new = self.remembered.as_deref() != Some(session.id());
        self.running.trace.push(
            if new { "session_create" } else { "session_resume" },
            json!({ "sessionId": session.id(), "mode": self.task.mode }),
        );
        const SAVE: &str = "UPDATE ai_sessions SET copilot_session_id = $2, updated_at = now() WHERE id = $1";
        self.app.db.all(SAVE, params![&self.conversation, session.id()]).await?;
        self.remembered = Some(session.id().to_owned());
        self.session = Some((session, lease));
        if self.task.error.is_none() {
            self.status("thinking", "Waiting for AI model to respond...");
        }
        Ok(())
    }

    /// Tells the AI something, and shows what it does until it stops.
    async fn say(&mut self, prompt: &str, files: Vec<Attachment>) -> Result<(), Halt> {
        self.error = None;
        let mut stop = self.running.stop.subscribe();
        let turn = {
            let (session, _) = self.session.as_ref().ok_or(Halt::Stopped)?;
            let session = session.clone();
            tokio::select! {
                turn = session.send(prompt, files.clone()) => turn,
                () = stopped(&mut stop) => return Err(Halt::Stopped),
            }
        };
        let mut turn = match turn {
            Err(Error::NotFound(_) | Error::Stopped) => {
                self.status("reconnecting", "Reconnecting to AI...");
                self.connect().await?;
                let (session, _) = self.session.as_ref().ok_or(Halt::Stopped)?;
                session.send(prompt, files).await?
            }
            turn => turn?,
        };
        let deck = self.task.content.trim_start().starts_with("BUILD_DECK");
        let start = Instant::now();
        let mut first = true;
        let mut tick = interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        self.heard_at = Instant::now();
        loop {
            let event = tokio::select! {
                () = stopped(&mut stop) => return Err(Halt::Stopped),
                event = turn.next() => event,
                line = note(&mut self.lines) => {
                    if line["question"].is_object() {
                        self.show("user_input_request", line["question"].clone());
                    } else if let Some(kind) = line["trace"]["type"].as_str() {
                        self.running.trace.note(kind, &line["trace"]["data"]);
                    }
                    self.heard_at = Instant::now();
                    continue;
                }
                _ = tick.tick() => {
                    let nothing = self.calls.is_empty() && self.open.is_empty() && self.speech.is_empty();
                    if nothing && PATIENCE.is_some_and(|most| self.heard_at.elapsed() > most && start.elapsed() > most) {
                        self.app.ai.engines.evict(&self.project).await;
                        return Err(Halt::Failed("AI got stuck thinking. Please retry.".into()));
                    }
                    self.tick(deck).await;
                    continue;
                }
            };
            let Some(event) = event else { break };
            self.heard_at = Instant::now();
            if first && event.kind.starts_with("assistant.") && self.task.error.is_none() {
                first = false;
                let plan = self.task.mode == "plan";
                self.status("thinking", if plan { "AI is analyzing the project..." } else { "AI is writing code..." });
            }
            self.hear(&event).await;
            if self.speech.len() > MAX_TURN_SAID {
                return Err(Halt::Failed("The answer of the AI was too long, so it was stopped.".into()));
            }
        }
        let used = !self.calls.is_empty();
        let pieces = self.speech.end(used);
        self.pieces(pieces);
        // Of those that never said how they ended.
        for (_, (name, _)) in std::mem::take(&mut self.open) {
            self.show("tool_result", json!({ "name": name, "success": true, "friendlyMessage": "Done" }));
        }
        Ok(())
    }

    async fn tick(&mut self, deck: bool) {
        if self.shown_at.elapsed() >= Duration::from_secs(3) {
            let doing = self.open.values().next().map(|(name, arguments)| words::doing(name, arguments));
            let busy = self.app.gemini.busy(&self.id);
            let message = patience(self.heard_at.elapsed(), deck, doing.as_deref(), busy.as_ref());
            self.status("thinking", &message);
        }
        if self.speech.len() >= self.saved + 500 && !self.app.turns.encrypt {
            self.saved = self.speech.len();
            const SAVE: &str = "
                UPDATE ai_messages SET content = $2, thinking_content = nullif($3, ''), had_tool_calls = $4 WHERE id = $1";
            if let Some(answer) = &self.answer {
                let values = params![answer, &self.speech.said, self.speech.thoughts(), !self.calls.is_empty()];
                if let Err(error) = self.app.db.all(SAVE, values).await {
                    tracing::warn!("an answer was not saved yet: {error:#}");
                }
            }
        }
        if self.traced_at.elapsed() >= Duration::from_secs(15) {
            self.traced_at = Instant::now();
            if let Err(error) = self.running.trace.save(&self.app.db, &self.payer).await {
                tracing::warn!("a trace was not saved yet: {error:#}");
            }
        }
    }

    async fn hear(&mut self, event: &Event) {
        self.running.trace.heard(&event.kind, &event.data);
        let own = event.agent_id.is_none();
        match &*event.kind {
            "assistant.message_delta" | "assistant.streaming_delta" if own => {
                let part = ["deltaContent", "content", "delta"].map(|name| event.text(name));
                let part = part.into_iter().find(|part| !part.is_empty()).unwrap_or_default();
                let pieces = self.speech.hear(event.text("messageId"), part);
                self.pieces(pieces);
            }
            "assistant.reasoning_delta" if own => {
                let part = ["deltaContent", "content"].map(|name| event.text(name));
                let part = part.into_iter().find(|part| !part.is_empty()).unwrap_or_default();
                let pieces = self.speech.think(part);
                self.pieces(pieces);
            }
            "assistant.message" if own => {
                let pieces = self.speech.complete(event.text("messageId"), event.text("content"));
                self.pieces(pieces);
            }
            "tool.execution_start" => self.tool(event),
            "tool.execution_complete" => self.tool_ended(event).await,
            "assistant.usage" => {
                let added = self.usage.add(&self.app.db, &self.payer, &self.conversation, &event.data).await;
                if let Err(error) = added {
                    tracing::error!("usage of project {} was not counted: {error:#}", self.project);
                }
            }
            "exit_plan_mode.requested" => {
                let plan = event.text("planContent");
                self.show("plan", json!({ "plan": {
                    "id": event.text("requestId"), "projectId": self.project, "summary": event.text("summary"),
                    "complexity": "moderate", "planContent": plan, "status": "draft",
                    "createdAt": crate::db::iso(chrono::Utc::now()), "steps": plan::steps(plan),
                }}));
            }
            "session.error" if own => {
                let (text, last) = rules::error(&event.data);
                tracing::warn!("the AI of project {} failed: {text}", self.project);
                if last {
                    self.told = true;
                    self.show("error", text.into());
                } else {
                    self.running.trace.error(&text, "runtime");
                    self.status("retrying", "AI paused — checking if more work is needed…");
                    self.error = Some(text);
                }
            }
            _ => {}
        }
    }

    fn tool(&mut self, event: &Event) {
        let name = ["toolName", "name"].map(|name| event.text(name)).into_iter().find(|name| !name.is_empty());
        let Some(name) = name.map(str::to_owned) else { return };
        let given = &event.data["arguments"];
        let arguments = if given["arguments"].is_object() { &given["arguments"] } else { given }.clone();
        let pieces = self.speech.use_tool();
        self.pieces(pieces);
        self.usage.tool();
        let call = event.text("toolCallId").to_owned();
        self.running.trace.tool(&call, &name, &arguments);
        let known = self.calls.iter().any(|(old, with)| *old == name && *with == arguments);
        if !known {
            self.calls.push((name.clone(), arguments.clone()));
        }
        let mut shown = json!({ "name": name, "friendlyMessage": words::doing(&name, &arguments), "arguments": arguments });
        if let Some(path) = words::file_of(&arguments) {
            shown["path"] = words::local(path).into();
        }
        if let Some(command) = text_of(&arguments, &["command", "cmd", "input"]) {
            shown["command"] = command.into();
        }
        let packages = if name.contains("install") || name.contains("package") { words::packages(&arguments) } else { Vec::new() };
        if !packages.is_empty() {
            shown["packages"] = packages.join(" ").into();
        }
        self.show("tool_call", shown);
        if let Some(file) = words::file_of(&arguments).and_then(|path| path.rsplit('/').next()) {
            let verb = [("create", "Creating"), ("edit", "Updating"), ("write", "Updating"), ("read", "Reading"),
                ("view", "Reading"), ("delete", "Deleting")];
            let verb = verb.iter().find(|(word, _)| name.contains(word)).map_or("Working on", |(_, verb)| verb);
            let status = json!({ "phase": "building", "message": format!("{verb} {file}...") });
            self.room.say(json!({ "type": "ai:status", "messageId": self.id, "data": status }));
            self.show("status", status);
        }
        self.open.insert(call, (name, arguments));
    }

    async fn tool_ended(&mut self, event: &Event) {
        let call = event.text("toolCallId");
        let Some((name, arguments)) = self.open.remove(call) else { return };
        // A tool of the runtime itself says what it did in the event.
        let mut found = self.results.lock().remove(call).unwrap_or_default();
        let resources = found["resources"].take();
        let result = if found["result"].is_null() { event.data["result"].clone() } else { found["result"].take() };
        let success = event.data["success"] != false && result["success"] != false;
        self.running.trace.tool_ended(call, &name, success, &result);

        let mut files = Vec::new();
        let mut widgets = Vec::new();
        for mut one in resources.as_array().into_iter().flatten().cloned() {
            files.extend(viewers::take_out(self.app, self.task.project, &mut one["resource"]).await);
            widgets.push(one);
        }
        let mut shown = json!({
            "name": name, "success": success, "friendlyMessage": words::done(&name, success), "args": arguments,
        });
        let path = files.iter().find_map(|file| file["projectPath"].as_str()).or(result["path"].as_str());
        if let Some(path) = path.or(words::file_of(&arguments)) {
            shown["path"] = words::local(path).into();
        }
        for name in ["linesAdded", "linesRemoved"] {
            if result[name].is_number() {
                shown[name] = result[name].clone();
            }
        }
        if !files.is_empty() {
            shown["artifacts"] = files.clone().into();
        }
        self.show("tool_result", shown);
        if !self.speech.thought.is_empty() {
            self.show("thinking_block_end", Value::Null);
        }
        self.speech.end_tool();
        for file in &mut files {
            file["toolName"] = name.as_str().into();
            self.show("artifact", file.clone());
        }
        for one in widgets {
            self.waits = true;
            self.show("mcp_ui_resource", json!({
                "toolCallId": format!("tc_{call}"), "connectorId": one["connectorId"], "toolName": name,
                "resource": one["resource"],
            }));
        }
        if success {
            self.follow_up(&name, &arguments, &result).await;
        }
    }

    /// What some tools want the browser to do.
    async fn follow_up(&mut self, name: &str, arguments: &Value, result: &Value) {
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        if let Some(wanted) = plan::hint(result, "integration_required").filter(|wanted| wanted["integrationId"].is_string())
            .or_else(|| (name == "request_integration" && arguments["integrationId"].is_string()).then(|| arguments.clone()))
        {
            let id = text(&wanted["integrationId"]);
            let known = integrations::find(&id);
            self.waits = true;
            self.show("integration_required", json!({
                "integrationId": id, "displayName": known.map_or(json!(id), |known| known["displayName"].clone()),
                "logoUrl": known.map(|known| &known["logoUrl"]), "reason": text(&wanted["reason"]),
            }));
        }
        match name {
            "provision_supabase" => {
                let wanted = plan::hint(result, "provision_supabase_required").unwrap_or_default();
                self.waits = true;
                self.show("provision_supabase_required", json!({
                    "name": text(&arguments["name"]), "reason": text(&wanted["reason"]),
                }));
            }
            "ask_clarification" if result["questions"].as_array().is_some_and(|all| !all.is_empty()) => {
                self.waits = true;
                self.show("clarification", json!({ "questions": result["questions"] }));
            }
            "create_plan" if result["plan"]["id"].is_string() => {
                let plan = &result["plan"];
                self.show("plan", json!({ "plan": plan }));
                const SAVE: &str = r#"
                    WITH plan AS (
                      INSERT INTO plans (id, project_id, summary, complexity, status, created_at)
                      VALUES ($1::jsonb->>'id', $2, $1::jsonb->>'summary', $1::jsonb->>'complexity', 'draft', now())
                      ON CONFLICT (id) DO NOTHING RETURNING id)
                    INSERT INTO plan_steps (id, plan_id, "order", title, description, details, status, file_paths)
                    SELECT step->>'id', plan.id, (step->>'order')::int, step->>'title', step->>'description',
                      step->>'details', 'pending', CASE WHEN jsonb_typeof(step->'filePaths') = 'array'
                        THEN ARRAY(SELECT jsonb_array_elements_text(step->'filePaths')) END
                    FROM plan, jsonb_array_elements($1::jsonb->'steps') step
                    ON CONFLICT (id) DO NOTHING"#;
                if let Err(error) = self.app.db.all(SAVE, params![crate::db::json(plan), &self.project]).await {
                    tracing::error!("a plan of project {} was not saved: {error:#}", self.project);
                }
            }
            "mark_step_complete" => {
                self.show("plan_step_update", json!({
                    "stepId": arguments["stepId"], "planId": arguments["planId"], "status": "completed",
                }));
            }
            _ => {}
        }
    }

    /// Some models stop before they have done anything.
    async fn go_on(&mut self, prompt: &str, files: Vec<Attachment>) -> Result<(), Halt> {
        if self.calls.is_empty() && self.speech.is_empty() && !self.told {
            self.status("retrying", "Model returned empty — retrying...");
            self.say(prompt, files).await?;
        }
        let build = rules::is_visual(&self.task.content) || rules::wants_build(&self.task.content);
        if build && self.task.mode != "plan" && !self.told {
            let mut rounds = Rounds::new(&self.task.content);
            while !self.waits && !self.told {
                match rounds.next(&self.calls) {
                    Next::Enough => break,
                    Next::GiveUp(why) => {
                        self.told = true;
                        self.show("error", why.into());
                    }
                    Next::GoOn(prompt) => {
                        self.speech.plain = true;
                        self.running.trace.again(rounds.count as i64, "no files were changed");
                        self.status("continuing", &format!("Continuing to build… (step {})", rounds.count));
                        self.say(prompt, Vec::new()).await?;
                    }
                }
            }
        }
        if self.told {
            return Ok(());
        }
        if let Some(error) = self.error.take() {
            self.show("error", error.into());
        } else if self.calls.is_empty() && self.speech.wrote_calls && self.speech.said.trim().is_empty() {
            let why = "This model streamed tool-like text but did not execute any tools. Switch to a model with tool \
                       calling support in AI Settings.";
            self.show("error", why.into());
        } else if self.calls.is_empty() && self.speech.is_empty() {
            let why = "The AI model returned an empty response. This may be a temporary provider issue — try again in a \
                       moment, or switch to a different model in AI Settings.";
            self.show("error", why.into());
        }
        Ok(())
    }

    /// The error that the preview shows, and what to tell the AI about it.
    async fn check(&mut self) -> Option<(String, String)> {
        let mut stop = self.running.stop.subscribe();
        tokio::select! {
            () = sleep(Duration::from_millis(1500)) => {}
            () = stopped(&mut stop) => return None,
        }
        let found = tokio::select! {
            found = broken::find(self.app, self.task.project) => found,
            () = stopped(&mut stop) => return None,
        };
        match found {
            Ok(error) => error.map(|error| (broken::tell(&error), error)).map(|(prompt, error)| (error, prompt)),
            Err(failure) => {
                tracing::warn!("a preview was not checked: {}", failure.reason());
                None
            }
        }
    }

    /// Has the AI repair what it broke.
    async fn repair(&mut self) -> Result<(), Halt> {
        let asked = self.task.error.is_some();
        if (!asked && self.calls.is_empty()) || self.told {
            return Ok(());
        }
        self.speech.plain = true;
        if asked {
            if let Some(error) = self.error.take() {
                self.show("error", error.into());
                self.show("auto_fix_complete", json!({ "success": false }));
                return Ok(());
            }
            self.status("verifying", "Verifying the fix...");
        } else {
            self.status("checking", "Checking preview for errors...");
        }
        let mut found = self.check().await;
        let mut tried = usize::from(asked);
        while let Some((_, prompt)) = found.take_if(|_| !asked && tried < REPAIRS) {
            tried += 1;
            self.show("status", json!({
                "phase": "fixing", "message": "Found an error — fixing it automatically...", "attempt": tried,
            }));
            let about = format!("\n\n---\n**Preview error detected — auto-fixing (attempt {tried}/{REPAIRS})...**\n\n");
            self.speech.said.push_str(&about);
            self.pieces(vec![("text_delta", about)]);
            self.say(&prompt, Vec::new()).await?;
            if let Some(error) = self.error.take() {
                self.show("error", error.into());
                break;
            }
            self.status("verifying", "Verifying the fix...");
            found = self.check().await;
        }
        match found {
            Some((error, _)) => self.show("auto_fix_complete", json!({ "success": false, "error": error })),
            None if tried > 0 => {
                self.status("fixed", "Error fixed successfully");
                self.show("auto_fix_complete", json!({ "success": true }));
            }
            None => {}
        }
        Ok(())
    }

    /// Makes a version of what the AI has changed.
    async fn commit(&mut self) -> Result<(), String> {
        let folder = self.app.projects.join(&self.project);
        let about = match &self.task.error {
            Some((error, _)) => format!("Fix runtime error: {}", error.chars().take(80).collect::<String>()),
            None => self.task.content.chars().take(100).collect(),
        };
        // The first line is the name of a version.
        let about = about.split_whitespace().collect::<Vec<_>>().join(" ");
        let commit = {
            let _alone = git::change(&self.project).await;
            let repository = git::Repository::ensure(&folder).await.map_err(|error| error.to_string())?;
            repository.commit_for(&about, "ai", Some(&self.id)).await.map_err(|error| error.to_string())?
        };
        let Some(commit) = commit else { return Ok(()) };
        self.show("version_created", json!({ "sha": commit.sha, "messageId": self.id }));
        self.version = Some(commit.sha);
        const CHANGED: &str = "UPDATE projects SET updated_at = now() WHERE id = $1";
        self.app.db.all(CHANGED, params![self.task.project]).await.map_err(|error| format!("{error:#}"))?;
        if self.task.error.is_none() {
            self.remember().await.map_err(|error| format!("{error:?}"))?;
        }
        previews::picture_later(self.app.clone(), self.task.project, Duration::from_secs(5));
        Ok(())
    }

    /// Notes what was asked, for the next conversation.
    async fn remember(&mut self) -> Result<(), Failure> {
        const TITLE: &str = "## Session Notes";
        let content = &self.task.content;
        let start: String = content.chars().take(120).collect::<String>().replace('\n', " ");
        let more = if content.chars().count() > 120 { "..." } else { "" };
        let today = chrono::Utc::now().format("%Y-%m-%d");
        let line = format!("\n- [{today}] User asked: \"{start}{more}\" — AI made file changes.");
        let owner = context::Owner::project(self.task.project);
        let file = owner.read(self.app, "memory.md").await?.unwrap_or_default();
        let text = file["content"].as_str().unwrap_or_default();
        let text = if text.contains(TITLE) {
            text.replacen(TITLE, &format!("{TITLE}{line}"), 1)
        } else {
            format!("{}\n\n{TITLE}{line}\n", text.trim_end())
        };
        owner.write(self.app, "memory.md", &text).await?;
        Ok(())
    }

    async fn save(&mut self) -> Result<(), rigo_common::db::Error> {
        let Some(answer) = &self.answer else { return Ok(()) };
        const SAVE: &str = "
            UPDATE ai_messages SET content = CASE WHEN $8 THEN NULL ELSE $2 END,
              encrypted_content = CASE WHEN $8 THEN pgp_sym_encrypt($2, $7)::text END, tool_calls = $3, tool_actions = $4,
              version_sha = $5, had_tool_calls = $9, thinking_content = nullif($6, '')
            WHERE id = $1";
        let calls = self.calls.iter().map(|(name, arguments)| json!({ "name": name, "arguments": arguments }));
        let values = params![
            answer, &self.speech.said, crate::db::json(&calls.collect()),
            crate::db::json(&words::actions(&self.calls, answer).into()), self.version.clone(), self.speech.thoughts(),
            &self.app.ai.passphrase, self.app.turns.encrypt, !self.calls.is_empty(),
        ];
        self.app.db.all(SAVE, values).await?;
        Ok(())
    }

    async fn finish(&mut self, outcome: Result<(), Halt>) {
        let app = self.app;
        // Node forgets the turn, and the runtime what it had in memory.
        self.lines = None;
        if let Some((session, lease)) = self.session.take() {
            lease.close_session(session.id()).await;
        }
        app.gemini.forget(&self.id);
        self.open.clear();
        let pieces = self.speech.end(!self.calls.is_empty());
        self.pieces(pieces);
        let (status, good) = match outcome {
            Ok(()) => ("completed", true),
            Err(Halt::Stopped) => ("aborted", false),
            Err(Halt::Failed(why)) => {
                tracing::warn!("a turn in project {} failed: {why}", self.project);
                self.show("error", why.into());
                ("error", false)
            }
        };
        if !self.calls.is_empty()
            && let Err(error) = self.commit().await
        {
            tracing::error!("project {} has no version of what the AI did: {error}", self.project);
        }
        let start: String = self.speech.said.chars().take(500).collect();
        self.room.say(json!({ "type": "ai:stream-end", "messageId": self.id, "finalContent": start }));
        if let Err(error) = self.save().await {
            tracing::error!("an answer in project {} was not saved: {error:#}", self.project);
        }
        if self.task.mode == "plan"
            && let Some(plan) = Some(&self.speech.said).filter(|said| !said.is_empty()).and_then(|said| plan::find(said))
            && let Err(error) = context::Owner::project(self.task.project).write(app, "plan.md", &plan).await
        {
            tracing::error!("a plan was not saved: {error:?}");
        }
        if let Some(usage) = self.usage.shown() {
            self.show("usage", usage);
        }
        // Someone who got nothing pays nothing.
        if good && (!self.calls.is_empty() || !self.speech.is_empty()) {
            let user = self.task.user.to_string();
            let why = if self.task.error.is_some() { "ai_fix" } else { "chat_message" };
            if let Err(error) = credits::take(&app.db, &user, &self.task.workspace, &self.project, 1, why).await {
                tracing::error!("a turn was not paid: {error:#}");
            }
        }
        if let Err(error) = self.running.trace.finish(&app.db, &self.payer, &self.usage, status).await {
            tracing::error!("a trace was not saved: {error:#}");
        }
        self.status("complete", "Done");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_is_explained() {
        let after = |seconds, deck, doing, busy| patience(Duration::from_secs(seconds), deck, doing, busy);
        assert_eq!(after(3, false, None, None), "Thinking…");
        assert_eq!(after(40, false, Some("App.tsx"), None), "Still working on App.tsx…");
        assert_eq!(after(70, false, Some("App.tsx"), None), "Waiting for AI provider response…");
        assert_eq!(after(20, true, None, None), "Crafting slide content and styling…");
        let busy = Busy { error: "slow".into(), status: 429, next: 0, attempt: 2 };
        assert_eq!(
            after(40, false, None, Some(&busy)),
            "⚠️ Provider error (429): slow\n\nRetrying in 0s… (attempt 2/12)"
        );
    }

    #[test]
    fn colors_stay() {
        assert_eq!(color(""), "#E57373");
        assert_eq!(color("a"), color("a"));
    }
}
