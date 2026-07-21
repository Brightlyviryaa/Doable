//! One Copilot runtime process and the sessions open in it.

use std::{
    collections::HashMap,
    ffi::OsString,
    fmt,
    future::Future,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use async_trait::async_trait;
use copilot_sdk::{
    Attachment, CapiSessionOptions, CliProgram, Client, ClientMode, ClientOptions,
    CreateSessionOptions, EventSubscription, GetAuthStatusResponse, MessageOptions, Model,
    NamedProviderConfig, PermissionRequestData, ProviderModelConfig, RequestId,
    ResumeSessionOptions, RuntimeConnection, SessionId, SpawnedProcessOptions,
    SystemMessageConfig, Tool, ToolSet,
    handler::{ExitPlanModeHandler, ExitPlanModeResult, PermissionHandler, PermissionResult},
    hooks::{
        HookContext, PostToolUseFailureInput, PostToolUseFailureOutput, PostToolUseInput,
        PostToolUseOutput, PreToolUseInput, PreToolUseOutput, SessionHooks,
    },
    rpc::ModeSetRequest,
    session_events::SessionMode,
    types::{AzureProviderOptions, ExitPlanModeData},
};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, mpsc},
    task::AbortHandle,
    time::{Duration, Instant, timeout},
};

use crate::{
    guard,
    limits::{CALL_TIMEOUT, MAX_SESSIONS, SEND_TIMEOUT, START_TIMEOUT, STOP_TIMEOUT},
    sandbox::Sandbox,
    turn::{Event, Hub, Queue, Stop},
};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Session {0} not found")]
    NotFound(String),
    #[error("Server busy — too many concurrent AI sessions. Please try again in a few minutes.")]
    Busy,
    #[error("AI engine stopped")]
    Stopped,
    #[error("the AI runtime did not answer in time ({0})")]
    Timeout(&'static str),
    #[error("invalid AI settings: {0}")]
    Settings(String),
    #[error("{0}")]
    Failed(String),
    #[error(transparent)]
    Runtime(#[from] copilot_sdk::Error),
}

impl Error {
    /// Whether a fresh connection with the same token might help.
    pub fn is_auth(&self) -> bool {
        let (Self::Runtime(_) | Self::Failed(_)) = self else {
            return false;
        };
        let text = self.to_string().to_lowercase();
        ["not authorized", "policy", "unauthorized", "401", "authentication", "token"]
            .iter()
            .any(|word| text.contains(word))
    }
}

/// A runtime call that cannot hang.
async fn call<T, E: Into<Error>>(
    name: &'static str,
    limit: Duration,
    work: impl Future<Output = Result<T, E>>,
) -> Result<T, Error> {
    match timeout(limit, work).await {
        Ok(result) => result.map_err(Into::into),
        Err(_) => Err(Error::Timeout(name)),
    }
}

#[derive(Clone)]
pub struct EngineConfig {
    /// The runtime to start; found by the SDK when unset.
    pub program: Option<PathBuf>,
    /// A runtime that is already running, instead of starting one.
    pub server: Option<(String, u16)>,
    /// Used when a session does not name a model.
    pub model: Option<String>,
    /// Signs in as this GitHub user instead of the machine's own.
    pub github_token: Option<String>,
    /// Where the runtime keeps its sessions.
    pub state_dir: PathBuf,
}

impl EngineConfig {
    pub fn from_env() -> Result<Self, Error> {
        let var = |name| std::env::var(name).ok().filter(|value| !value.is_empty());
        let state_dir = match (var("COPILOT_HOME"), std::env::home_dir()) {
            (Some(dir), _) => dir.into(),
            (None, Some(home)) => home.join(".copilot"),
            (None, None) => return Err(Error::Settings("no home directory".into())),
        };
        Ok(Self {
            program: var("COPILOT_CLI_PATH").map(Into::into),
            server: var("COPILOT_CLI_URL").map(|url| parse_server(&url)).transpose()?,
            model: var("COPILOT_DEFAULT_MODEL"),
            github_token: None,
            state_dir,
        })
    }
}

/// Accepts `8080`, `host:8080` and `http://host:8080`.
fn parse_server(url: &str) -> Result<(String, u16), Error> {
    let address = url.strip_prefix("http://").unwrap_or(url).trim_end_matches('/');
    let (host, port) = address.rsplit_once(':').unwrap_or(("localhost", address));
    match port.parse() {
        Ok(port) if port > 0 && !host.is_empty() && !host.contains('/') => Ok((host.into(), port)),
        _ => Err(Error::Settings(format!("COPILOT_CLI_URL is not an address: {url}"))),
    }
}

/// What the runtime inherits. It runs what a model asks for, so it gets none of
/// this server's own secrets.
fn runtime_env(own_token: bool) -> Vec<(OsString, OsString)> {
    const NAMES: [&str; 25] = [
        "PATH", "HOME", "USER", "LOGNAME", "LANG", "TZ", "TMPDIR", "TEMP", "TMP", "USERPROFILE",
        "APPDATA", "LOCALAPPDATA", "SYSTEMROOT", "COMSPEC", "PATHEXT", "SSL_CERT_FILE",
        "SSL_CERT_DIR", "NODE_EXTRA_CA_CERTS", "HTTP_PROXY", "HTTPS_PROXY", "NO_PROXY",
        "ALL_PROXY", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_RUNTIME_DIR",
    ];
    const TOKENS: [&str; 4] = ["COPILOT_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN", "GH_HOST"];
    std::env::vars_os()
        .filter(|(name, _)| {
            let name = name.to_string_lossy().to_uppercase();
            NAMES.contains(&&*name)
                || name.starts_with("LC_")
                || !own_token && TOKENS.contains(&&*name)
        })
        .collect()
}

/// A model service used with the user's own key.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Provider {
    /// `openai`, `azure` or `anthropic`.
    #[serde(rename = "type")]
    pub kind: Option<String>,
    /// `completions` or `responses`.
    pub wire_api: Option<String>,
    pub base_url: String,
    pub api_key: Option<String>,
    pub bearer_token: Option<String>,
    pub azure: Option<Azure>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Azure {
    pub api_version: Option<String>,
}

impl fmt::Debug for Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Provider")
            .field("kind", &self.kind)
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

/// Told about every tool call. Must return quickly.
pub trait ToolProgress: Send + Sync + 'static {
    fn started(&self, tool: &str, args: &Value);
    fn ended(&self, tool: &str, args: &Value, result: &Value);
}

#[derive(Clone, Default)]
pub struct SessionConfig {
    pub model: Option<String>,
    pub provider: Option<Provider>,
    pub directory: Option<PathBuf>,
    pub system_prompt: Option<String>,
    /// The app's own tools. One named like a built-in tool replaces it.
    pub tools: Vec<Tool>,
    pub skills: Vec<PathBuf>,
    /// Decides what the session may touch. Without one it gets no built-in
    /// tools, and every request for permission is refused.
    pub sandbox: Option<Arc<Sandbox>>,
    pub progress: Option<Arc<dyn ToolProgress>>,
    /// Generated apps have a database, so keeping data in the browser is
    /// refused.
    pub app_db: bool,
}

/// The runtime's tools a session gets. There is no shell among them: it would
/// run outside any jail, so the app has to bring its own.
const BUILT_IN_TOOLS: [&str; 16] = [
    "view", "grep", "glob", "create", "edit", "apply_patch", "str_replace_editor", "web_fetch",
    "report_intent", "exit_plan_mode", "task_complete", "task", "read_agent", "write_agent",
    "list_agents", "skill",
];

struct Gate(Option<Arc<Sandbox>>);

#[async_trait]
impl PermissionHandler for Gate {
    async fn handle(
        &self,
        _: SessionId,
        _: RequestId,
        data: PermissionRequestData,
    ) -> PermissionResult {
        let Some(sandbox) = &self.0 else {
            return PermissionResult::reject(None);
        };
        match sandbox.check(&Value::from(data)) {
            Ok(()) => PermissionResult::approve_once(),
            Err(denial) => PermissionResult::reject(denial.feedback),
        }
    }
}

/// Leaves plan mode the way the runtime recommends. The plan itself reaches
/// the user as an event.
struct AcceptPlan;

#[async_trait]
impl ExitPlanModeHandler for AcceptPlan {
    async fn handle(
        &self,
        _: SessionId,
        _: Option<RequestId>,
        data: ExitPlanModeData,
    ) -> ExitPlanModeResult {
        let mut result = ExitPlanModeResult::default();
        result.approved = true;
        result.selected_action = Some(data.recommended_action);
        result
    }
}

struct Hooks {
    directory: Option<String>,
    planning: Arc<AtomicBool>,
    app_db: bool,
    progress: Option<Arc<dyn ToolProgress>>,
}

#[async_trait]
impl SessionHooks for Hooks {
    async fn on_pre_tool_use(
        &self,
        input: PreToolUseInput,
        _: HookContext,
    ) -> Option<PreToolUseOutput> {
        let tool = &*input.tool_name;
        let rewritten = self
            .directory
            .as_deref()
            .and_then(|root| guard::rewrite_args(tool, &input.tool_args, root));
        let args = rewritten.as_ref().unwrap_or(&input.tool_args);
        if let Some(progress) = &self.progress {
            progress.started(tool, args);
        }
        let planning = self.planning.load(Ordering::Relaxed);
        if let Some(reason) = guard::refusal(tool, args, planning, self.app_db) {
            tracing::info!(tool, "tool call refused");
            return Some(PreToolUseOutput {
                permission_decision: Some("deny".into()),
                permission_decision_reason: Some(reason),
                ..Default::default()
            });
        }
        rewritten.map(|args| PreToolUseOutput {
            modified_args: Some(args),
            ..Default::default()
        })
    }

    async fn on_post_tool_use(
        &self,
        input: PostToolUseInput,
        _: HookContext,
    ) -> Option<PostToolUseOutput> {
        if let Some(progress) = &self.progress {
            progress.ended(&input.tool_name, &input.tool_args, &input.tool_result);
        }
        None
    }

    async fn on_post_tool_use_failure(
        &self,
        input: PostToolUseFailureInput,
        _: HookContext,
    ) -> Option<PostToolUseFailureOutput> {
        if let Some(progress) = &self.progress {
            let result = json!({ "resultType": "failure", "error": input.error });
            progress.ended(&input.tool_name, &input.tool_args, &result);
        }
        None
    }
}

/// Sets what creating and resuming a session have in common.
macro_rules! configure {
    ($options:expr, $config:expr, $model:expr, $planning:expr) => {{
        let mut options = $options;
        let config = $config;
        let built_in: &[&str] = match config.sandbox {
            Some(_) => &BUILT_IN_TOOLS,
            None => &[],
        };
        let tools = ToolSet::new().add_builtin_many(built_in)?.add_custom("*")?;
        options.tools.available_tools = Some(tools.into());
        options.tools.definitions = Some(config.tools);
        options.skills.enabled = Some(!config.skills.is_empty());
        options.skills.directories = Some(config.skills);
        options.events.streaming = Some(true);
        options.permissions.on_request = Some(Arc::new(Gate(config.sandbox)));
        options.interaction.on_exit_plan_mode_request = Some(Arc::new(AcceptPlan));
        options.hooks.handlers = Some(Arc::new(Hooks {
            directory: config
                .directory
                .as_ref()
                .map(|directory| directory.to_string_lossy().into_owned()),
            planning: $planning,
            app_db: config.app_db,
            progress: config.progress,
        }));
        options.working_directory = config.directory;
        options.system_message = config
            .system_prompt
            .map(|text| SystemMessageConfig::new().with_mode("replace").with_content(text));
        if let Some(provider) = config.provider {
            let model = $model
                .as_deref()
                .ok_or_else(|| Error::Settings("no model chosen".into()))?;
            let (connection, model) = own_provider(provider, model);
            options.inference.default_provider = Some(Some(PROVIDER.into()));
            options.inference.providers = Some(vec![connection]);
            options.inference.models = Some(vec![model]);
            options.github.capi = Some(CapiSessionOptions::default().with_enabled(false));
        }
        options.model = $model;
        options
    }};
}

const PROVIDER: &str = "own";

fn own_provider(provider: Provider, model: &str) -> (NamedProviderConfig, ProviderModelConfig) {
    let mut connection = NamedProviderConfig::new(PROVIDER, provider.base_url);
    connection.provider_type = provider.kind;
    connection.wire_api = provider.wire_api;
    connection.api_key = provider.api_key;
    connection.bearer_token = provider.bearer_token;
    connection.azure = provider.azure.map(|azure| {
        let mut options = AzureProviderOptions::default();
        options.api_version = azure.api_version;
        options
    });
    (connection, ProviderModelConfig::new(model, PROVIDER))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Interactive,
    Plan,
    Autopilot,
}

pub struct Engine {
    client: Client,
    model: Option<String>,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    room: Arc<Semaphore>,
}

impl Engine {
    pub async fn start(config: EngineConfig) -> Result<Self, Error> {
        let runtime = match config.server {
            Some((host, port)) => RuntimeConnection::for_tcp(host, port),
            None => {
                let mut process = SpawnedProcessOptions::new()
                    .with_owned(|owned| owned.with_base_directory(&config.state_dir));
                process.program = config.program.map_or(CliProgram::Resolve, CliProgram::Path);
                process.working_directory = config.state_dir.clone();
                process.env = Some(runtime_env(config.github_token.is_some()));
                tokio::task::spawn_blocking(move || std::fs::create_dir_all(config.state_dir))
                    .await
                    .map_err(|error| Error::Failed(error.to_string()))?
                    .map_err(|error| Error::Failed(format!("cannot keep AI sessions: {error}")))?;
                RuntimeConnection::for_spawned_stdio(process)
            }
        };
        // Without this mode, sessions of different users would share memory
        // and history, and a project could bring hooks the runtime then runs.
        let mut options = ClientOptions::new(ClientMode::Empty).with_runtime(runtime);
        options.github.use_logged_in_user = Some(config.github_token.is_none());
        options.github.token = config.github_token;
        options.observability.disable_client_telemetry = true;
        Ok(Self {
            client: call("start", START_TIMEOUT, Client::start(options)).await?,
            model: config.model,
            sessions: Mutex::default(),
            room: Arc::new(Semaphore::new(MAX_SESSIONS)),
        })
    }

    /// Ends every session and the runtime. Sessions can be resumed later.
    pub async fn stop(&self) {
        self.room.close();
        let sessions = std::mem::take(&mut *self.sessions.lock());
        for session in sessions.values() {
            session.hub.fail("AI engine stopped");
        }
        match timeout(STOP_TIMEOUT, self.client.stop()).await {
            Ok(Ok(())) => return,
            Ok(Err(error)) => tracing::warn!(%error, "AI runtime did not stop cleanly"),
            Err(_) => tracing::warn!("AI runtime did not stop in time"),
        }
        self.client.force_stop();
    }

    /// Whether the runtime is still there.
    pub fn is_alive(&self) -> bool {
        !self.room.is_closed() && !self.client.connection_closed().is_cancelled()
    }

    pub fn process_id(&self) -> Option<u32> {
        self.client.pid()
    }

    pub fn session_count(&self) -> usize {
        self.sessions.lock().len()
    }

    pub async fn create_session(&self, config: SessionConfig) -> Result<Arc<Session>, Error> {
        let permit = self.make_room().await?;
        let planning = Arc::new(AtomicBool::new(false));
        let model = config.model.clone().or_else(|| self.model.clone());
        let options = CreateSessionOptions::default();
        let options = configure!(options, config, model, planning.clone());
        let prepared = self.client.prepare_session(options)?;
        self.open(prepared, planning, permit).await
    }

    /// Opens a session from an earlier run. The configuration is not stored
    /// with it and has to be given again.
    pub async fn resume_session(
        &self,
        id: &str,
        config: SessionConfig,
    ) -> Result<Arc<Session>, Error> {
        self.close_session(id).await;
        let permit = self.make_room().await?;
        let planning = Arc::new(AtomicBool::new(false));
        let model = config.model.clone().or_else(|| self.model.clone());
        let options = ResumeSessionOptions::new(SessionId::from(id));
        let options = configure!(options, config, model, planning.clone());
        let prepared = self.client.prepare_resume_session(options)?;
        self.open(prepared, planning, permit).await
    }

    async fn open(
        &self,
        prepared: copilot_sdk::session::PreparedSession,
        planning: Arc<AtomicBool>,
        permit: OwnedSemaphorePermit,
    ) -> Result<Arc<Session>, Error> {
        let hub = Arc::new(Hub::default());
        // The SDK keeps events without limit until they are read, so one task
        // reads them as they come and applies the limits.
        let (overrun, mut overruns) = mpsc::channel(1);
        let pump = tokio::spawn(pump(prepared.subscribe(), hub.clone(), overrun));
        let pump = AbortOnDrop(pump.abort_handle());
        let inner = call("session", CALL_TIMEOUT, prepared.start()).await?;
        let id = inner.id().to_string();
        let session = Arc::new(Session {
            id: id.clone(),
            inner,
            hub,
            planning,
            last_used: Mutex::new(Instant::now()),
            _pump: pump,
            _permit: permit,
        });
        let watched = Arc::downgrade(&session);
        tokio::spawn(async move {
            while let (Some(stop), Some(session)) = (overruns.recv().await, watched.upgrade()) {
                session.stop_work(stop).await;
            }
        });
        let replaced = self.sessions.lock().insert(id, session.clone());
        if self.room.is_closed() {
            self.sessions.lock().clear();
            return Err(Error::Stopped);
        }
        drop(replaced);
        Ok(session)
    }

    /// Waits for a free place, closing the session unused the longest if needed.
    async fn make_room(&self) -> Result<OwnedSemaphorePermit, Error> {
        loop {
            match self.room.clone().try_acquire_owned() {
                Ok(permit) => return Ok(permit),
                Err(tokio::sync::TryAcquireError::Closed) => return Err(Error::Stopped),
                Err(tokio::sync::TryAcquireError::NoPermits) => {}
            }
            let oldest = {
                let mut sessions = self.sessions.lock();
                let oldest = sessions
                    .iter()
                    // Nobody else holds it, so nobody can be about to use it.
                    .filter(|(_, session)| {
                        Arc::strong_count(session) == 1 && session.hub.is_idle()
                    })
                    .min_by_key(|(_, session)| *session.last_used.lock())
                    .map(|(id, _)| id.clone());
                oldest.and_then(|id| sessions.remove(&id))
            };
            oldest.ok_or(Error::Busy)?.close().await;
        }
    }

    pub fn session(&self, id: &str) -> Result<Arc<Session>, Error> {
        let session = self.sessions.lock().get(id).cloned();
        session.ok_or_else(|| Error::NotFound(id.into()))
    }

    /// Closes a session. It can be resumed later.
    pub async fn close_session(&self, id: &str) {
        let session = self.sessions.lock().remove(id);
        if let Some(session) = session {
            session.close().await;
        }
    }

    /// Deletes a session and its history, open or not.
    pub async fn delete_session(&self, id: &str) -> Result<(), Error> {
        self.close_session(id).await;
        let id = SessionId::from(id);
        call("delete", CALL_TIMEOUT, self.client.delete_session(&id)).await
    }

    pub async fn models(&self) -> Result<Vec<Model>, Error> {
        call("models", CALL_TIMEOUT, self.client.list_models()).await
    }

    pub async fn auth_status(&self) -> Result<GetAuthStatusResponse, Error> {
        call("auth status", CALL_TIMEOUT, self.client.get_auth_status()).await
    }
}

struct AbortOnDrop(AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn pump(mut events: EventSubscription, hub: Arc<Hub>, overruns: mpsc::Sender<Stop>) {
    while let Ok(event) = events.recv().await {
        if let Some(stop) = hub.publish(event.into()) {
            // When one is already waiting, that is enough.
            let _ = overruns.try_send(stop);
        }
    }
    hub.fail("The connection to the AI was lost.");
}

pub struct Session {
    id: String,
    inner: copilot_sdk::session::Session,
    hub: Arc<Hub>,
    planning: Arc<AtomicBool>,
    last_used: Mutex<Instant>,
    _pump: AbortOnDrop,
    _permit: OwnedSemaphorePermit,
}

impl Session {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub async fn set_mode(&self, mode: Mode) -> Result<(), Error> {
        self.planning.store(mode == Mode::Plan, Ordering::Relaxed);
        let request = ModeSetRequest {
            mode: match mode {
                Mode::Interactive => SessionMode::Interactive,
                Mode::Plan => SessionMode::Plan,
                Mode::Autopilot => SessionMode::Autopilot,
            },
            ..Default::default()
        };
        call("mode", CALL_TIMEOUT, self.inner.rpc().mode().set(request)).await?;
        Ok(())
    }

    /// Sends a message. The turn ends with `session.idle` or `session.error`;
    /// dropping it before that stops the AI.
    pub async fn send(
        self: &Arc<Self>,
        prompt: &str,
        attachments: Vec<Attachment>,
    ) -> Result<Turn, Error> {
        *self.last_used.lock() = Instant::now();
        let mut message = MessageOptions::new(prompt);
        if !attachments.is_empty() {
            message = message.with_attachments(attachments);
        }
        let turn = Turn {
            queue: self.hub.open(),
            session: self.clone(),
        };
        let settled = async { Ok::<_, Error>(self.hub.settled().await) };
        call("abort", CALL_TIMEOUT, settled).await?;
        call("send", SEND_TIMEOUT, self.inner.send(message)).await?;
        Ok(turn)
    }

    /// Sends a message and returns the last thing the AI said.
    pub async fn ask(self: &Arc<Self>, prompt: &str, limit: Duration) -> Result<String, Error> {
        let answer = async {
            let mut turn = self.send(prompt, Vec::new()).await?;
            let mut answer = String::new();
            while let Some(event) = turn.next().await {
                match &*event.kind {
                    "assistant.message" if event.agent_id.is_none() => {
                        answer = event.text("content").into();
                    }
                    "session.error" => return Err(Error::Failed(event.text("message").into())),
                    _ => {}
                }
            }
            Ok(answer)
        };
        call("answer", limit, answer).await
    }

    /// Stops the current turn. Its reader sees `session.idle` at once.
    pub async fn abort(&self) {
        let stop = self.hub.stop();
        self.hub.abort();
        self.stop_work(stop).await;
    }

    async fn stop_work(&self, _until_done: Stop) {
        if let Err(error) = call("abort", CALL_TIMEOUT, self.inner.abort()).await {
            tracing::warn!(session = self.id, %error, "could not stop the AI");
        }
    }

    pub async fn history(&self) -> Result<Vec<Event>, Error> {
        let events = call("history", CALL_TIMEOUT, self.inner.get_events()).await?;
        Ok(events.into_iter().map(Into::into).collect())
    }

    async fn close(&self) {
        self.hub.fail("AI session closed");
        if let Err(error) = call("close", CALL_TIMEOUT, self.inner.disconnect()).await {
            tracing::warn!(session = self.id, %error, "could not close an AI session");
        }
    }
}

/// The answer to one message, as it arrives.
pub struct Turn {
    queue: Arc<Queue>,
    session: Arc<Session>,
}

impl Turn {
    pub async fn next(&mut self) -> Option<Arc<Event>> {
        let (event, silent) = self.queue.next().await?;
        *self.session.last_used.lock() = Instant::now();
        if silent {
            self.stop_work();
        }
        Some(event)
    }

    fn stop_work(&self) {
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let session = self.session.clone();
            let stop = session.hub.stop();
            runtime.spawn(async move { session.stop_work(stop).await });
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        // Another reader may be waiting for the same answer.
        if self.queue.close() && self.session.hub.is_idle() {
            self.stop_work();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_addresses() {
        for (url, expected) in [
            ("8080", ("localhost", 8080)),
            ("copilot:4321", ("copilot", 4321)),
            ("http://127.0.0.1:1/", ("127.0.0.1", 1)),
        ] {
            assert_eq!(parse_server(url).unwrap(), (expected.0.into(), expected.1));
        }
        for url in ["", "host", "host:0", ":80", "https://host:1", "http://a/b:1", "h:70000"] {
            assert!(parse_server(url).is_err(), "{url}");
        }
    }
}
