//! The AI inside of the apps that users make. The workspace pays for it, and its
//! key never leaves this server.

use std::{convert::Infallible, env::var, time::Instant};

use axum::{
    extract::State,
    http::HeaderMap,
    response::{
        IntoResponse,
        sse::{Event, Sse},
    },
};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::ai_providers::service;
use crate::{
    Shared,
    apps::Caller,
    engine::{embedder, engine},
    http::{Answer, Failure, Json, answer, refuse},
    limits::{MAX_SAID, MAX_SPOKEN},
    params,
    providers::{Chat, vector_size},
    thinking::Thinking,
};

type Spoken = Json<MAX_SPOKEN>;

fn number(name: &str, usual: u64) -> u64 {
    var(name).ok().and_then(|value| value.trim().parse().ok()).unwrap_or(usual)
}

fn deny<T>(status: u16, code: &str, message: &str) -> Result<T, Failure> {
    refuse(status, json!({ "ok": false, "error": { "code": code, "message": message } }))
}

fn invalid<T>(message: &str) -> Result<T, Failure> {
    deny(400, "PARAMS_INVALID", message)
}

/// As JavaScript counts.
fn length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// About how many tokens a text of this length is, when the service does not say.
fn tokens(length: usize) -> u64 {
    length.div_ceil(4) as u64
}

/// One use of the AI by an app.
struct Use {
    app: Shared,
    caller: Caller,
    /// `chat` or `embed`.
    what: &'static str,
    /// Who uses the app, as far as its server says so.
    visitor: Option<String>,
    settings: Value,
    start: Instant,
}

impl Use {
    /// Checks that the app may use it at all.
    async fn begin(app: Shared, caller: Caller, headers: &HeaderMap, what: &'static str) -> Result<Self, Failure> {
        let start = Instant::now();
        if !caller.may_use(&format!("ai.{what}")) {
            return deny(403, "TOOL_NOT_ALLOWED", &format!("This API key may not call ai.{what}"));
        }
        if !caller.has_turn(&app) {
            return deny(429, "RATE_LIMITED", "Per-project rate limit exceeded");
        }
        let visitor = headers.get("x-doable-app-user").and_then(|value| value.to_str().ok());
        let visitor = visitor.filter(|visitor| caller.server && !visitor.is_empty()).map(str::to_owned);
        const QUERY: &str = "
            SELECT enabled, default_model, model_allowlist, budget_tokens::float8 AS budget,
              per_user_budget_tokens::float8 AS visitor_budget, max_input_tokens, max_output_tokens, system_prompt,
              system_prompt_override, thinking_visibility, chat_model_override,
              coalesce(embedding_model_override, embedding_model) AS embedding_model, embedding_provider_id
            FROM project_ai_settings WHERE project_id = $1";
        let settings = app.db.one(QUERY, params![caller.project]).await?.unwrap_or_default();
        Ok(Self { app, caller, what, visitor, settings, start })
    }

    fn check_enabled(&self) -> Result<(), Failure> {
        if self.settings["enabled"] == false {
            return deny(503, "AI_DISABLED_FOR_PROJECT", "Doable AI is disabled for this project");
        }
        Ok(())
    }

    fn text(&self, name: &str) -> Option<&str> {
        self.settings[name].as_str().filter(|text| !text.is_empty())
    }

    /// Whether so many tokens more are too many.
    async fn check_budget(&self, tokens: u64) -> Result<(), Failure> {
        let [project, visitor] = ["budget", "visitor_budget"].map(|name| self.settings[name].as_f64());
        let visitor = visitor.filter(|_| self.visitor.is_some());
        if project.is_none() && visitor.is_none() {
            return Ok(());
        }
        const QUERY: &str = "
            SELECT coalesce(sum(total_tokens), 0)::float8 AS project,
              coalesce(sum(total_tokens) FILTER (WHERE app_user_id = $2), 0)::float8 AS visitor
            FROM ai_usage_log WHERE project_id = $1 AND is_runtime AND created_at >= now() - make_interval(secs =>
              coalesce((SELECT budget_window_sec FROM project_ai_settings WHERE project_id = $1), 2592000))";
        let used = self.app.db.one(QUERY, params![self.caller.project, self.visitor.as_deref()]).await?.unwrap_or_default();
        let spent = |budget: Option<f64>, name: &str| {
            budget.is_some_and(|budget| used[name].as_f64().unwrap_or(0.0) + tokens as f64 > budget)
        };
        let why = if spent(project, "project") {
            "Project token budget exceeded"
        } else if spent(visitor, "visitor") {
            "Per-user token budget exceeded"
        } else {
            return Ok(());
        };
        self.note("denied", Some("BUDGET_EXCEEDED")).await;
        deny(402, "BUDGET_EXCEEDED", why)
    }

    async fn note(&self, status: &str, error: Option<&str>) {
        self.caller.note_error(&self.app, "doable.ai", &format!("ai.{}", self.what), status, error, self.start).await;
    }

    fn elapsed(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    /// Writes down what it cost. Ten times as much as is usual for the project is
    /// shown to the admins.
    async fn count(&self, model: &str, [read, written]: [u64; 2], size: Option<usize>) {
        const QUERY: &str = "
            WITH usual AS (
              SELECT coalesce(sum(total_tokens), 0)::float8 AS total, count(*)::float8 AS count FROM ai_usage_log
              WHERE project_id = $3::uuid AND is_runtime AND NOT is_flagged_abuse AND created_at >= now() - interval '30 days'
            ), payer AS (
              SELECT coalesce((SELECT id FROM users WHERE id = $1::uuid), owner_id) AS id FROM workspaces WHERE id = $2::uuid
            ), used AS (
              SELECT $6::int AS read, $7::int AS written
            )
            INSERT INTO ai_usage_log (user_id, workspace_id, project_id, provider, model, mode, prompt_tokens,
              completion_tokens, total_tokens, duration_ms, is_runtime, app_user_id, owner_user_id, owner_workspace_id,
              embed_dims, is_flagged_abuse)
            SELECT payer.id, $2, $3, 'doable.ai', $4, $5, read, written, read + written, $8::int, true, left($9, 200),
              payer.id, $2, $10::int, read + written > 0 AND read + written >= 10 * (total + read + written) / (count + 1)
            FROM usual, payer, used";
        let small = |number: u64| i32::try_from(number).unwrap_or(i32::MAX / 2);
        let caller = &self.caller;
        let written = params![
            caller.user, caller.workspace, caller.project, model, format!("runtime-{}", self.what), small(read),
            small(written), small(self.elapsed()), self.visitor.as_deref(), size.map(|size| small(size as u64)),
        ];
        if let Err(error) = self.app.db.all(QUERY, written).await {
            tracing::error!("cannot count what the AI of project {} used: {error:#}", caller.project);
        }
    }
}

/// Reads the messages, and what the project always tells the AI.
fn conversation(body: &Value, this: &Use) -> Result<Vec<Value>, Failure> {
    let given = body["messages"].as_array().filter(|messages| !messages.is_empty());
    let Some(given) = given else { return invalid("messages[] is required and must be non-empty") };
    let most = number("DOABLE_APP_AI_MAX_MESSAGES", 64);
    if given.len() as u64 > most {
        return invalid(&format!("messages[] exceeds {most}"));
    }
    let known = |message: &&Value| {
        matches!(message["role"].as_str(), Some("user" | "assistant" | "system")) && message["content"].is_string()
    };
    if !given.iter().all(|message| known(&message)) {
        return invalid("messages[] entries must be {role, content}");
    }
    let rules = this.text("system_prompt");
    let more = this.text("system_prompt_override").filter(|more| Some(*more) != rules);
    let rules: Vec<_> = rules.into_iter().chain(more).collect();
    let rules = (!rules.is_empty()).then(|| json!({ "role": "system", "content": rules.join("\n\n") }));
    let given = given.iter().map(|message| json!({ "role": message["role"], "content": message["content"] }));
    Ok(rules.into_iter().chain(given).collect())
}

pub async fn chat(State(app): State<Shared>, caller: Caller, headers: HeaderMap, body: Spoken) -> Answer {
    let this = Use::begin(app, caller, &headers, "chat").await?;
    let body = body.or_empty().value()?;
    let messages = conversation(&body, &this)?;
    this.check_enabled()?;

    let found = engine(&this.app, this.caller.workspace, this.caller.user).await?;
    let model = this.text("chat_model_override").or(this.text("default_model")).or(found.model.as_deref());
    let Some(model) = model.map(str::to_owned) else {
        return deny(503, "PROVIDER_ERROR", "No model resolved for this workspace");
    };
    if let Some(models) = this.settings["model_allowlist"].as_array() {
        if models.is_empty() {
            return deny(403, "MODEL_NOT_ALLOWED", "Project allows no models");
        }
        if !models.iter().any(|one| *one == *model) {
            return deny(403, "MODEL_NOT_ALLOWED", &format!("Model \"{model}\" is not in the project's allow-list"));
        }
    }

    let lengths: Vec<_> = messages.iter().map(|message| length(message["content"].as_str().unwrap_or_default())).collect();
    let read: u64 = lengths.iter().map(|length| tokens(*length)).sum();
    // Answers of tools are long.
    let most = || number("DOABLE_APP_AI_MAX_INPUT_TOKENS", 8_000).max(32_000);
    let most = this.settings["max_input_tokens"].as_u64().unwrap_or_else(most);
    if read > most {
        return deny(400, "INPUT_TOO_LARGE", &format!("Estimated input tokens {read} exceeds cap {most}"));
    }
    let most = this.settings["max_output_tokens"].as_u64();
    let most = most.unwrap_or_else(|| number("DOABLE_APP_AI_MAX_OUTPUT_TOKENS", 2_000));
    let wanted = body["max_tokens"].as_f64().filter(|wanted| *wanted > 0.0);
    let most = wanted.map_or(most, |wanted| most.min((wanted as u64).max(1)));
    this.check_budget(read + most).await?;

    let Some(provider) = found.provider else {
        this.note("error", Some("PROVIDER_ERROR")).await;
        return deny(503, "PROVIDER_ERROR", "No AI provider configured for this workspace");
    };
    let Ok(turn) = this.app.ai.chats.clone().try_acquire_owned() else {
        return deny(503, "PROVIDER_ERROR", "Too many apps use the AI at the moment. Try again shortly.");
    };
    let live = body["stream"] != false;
    // Joined with a space.
    let read = tokens(lengths.iter().sum::<usize>() + lengths.len().saturating_sub(1));
    let hidden = !matches!(this.text("thinking_visibility"), Some("auto" | "always-show"));
    let work = Work { this, model, hidden, read };
    if !live {
        // Goes on, and counts, when who asked does not wait for it.
        let work = tokio::spawn(async move {
            let _turn = turn;
            let mut listener = Listener::Whole(String::new());
            let usage = work.run(&provider, &messages, most, &mut listener).await?;
            let Listener::Whole(said) = listener else { return Err("nothing was said".into()) };
            let said = if work.hidden { said.trim() } else { &said };
            Ok::<_, String>(json!({ "ok": true, "content": said, "usage": usage, "elapsed_ms": work.this.elapsed() }))
        });
        return match work.await? {
            Ok(said) => answer(200, said),
            Err(why) => deny(503, "PROVIDER_ERROR", &why),
        };
    }

    let (sender, receiver) = mpsc::channel::<String>(8);
    tokio::spawn(async move {
        let _turn = turn;
        let mut listener = Listener::Live(sender);
        listener.tell("status", json!({ "phase": "thinking" })).await;
        match work.run(&provider, &messages, most, &mut listener).await {
            Ok(usage) => {
                let end = json!({ "finish_reason": "stop", "usage": usage, "elapsed_ms": work.this.elapsed() });
                listener.tell("done", end).await;
            }
            Err(why) => {
                listener.tell("error", why.into()).await;
            }
        }
        if let Listener::Live(sender) = listener {
            let _ = sender.send("[DONE]".into()).await;
        }
    });
    let events = futures_util::stream::unfold(receiver, |mut receiver| async {
        let event = Event::default().data(receiver.recv().await?);
        Some((Ok::<_, Infallible>(event), receiver))
    });
    Ok(([("x-accel-buffering", "no")], Sse::new(events)).into_response())
}

/// Who hears what the model says.
enum Listener {
    /// All at once, at the end.
    Whole(String),
    Live(mpsc::Sender<String>),
}

impl Listener {
    /// Whether they still listen.
    async fn tell(&mut self, kind: &str, what: Value) -> bool {
        match self {
            Self::Whole(said) => {
                said.push_str(what.as_str().unwrap_or_default());
                true
            }
            Self::Live(sender) => sender.send(json!({ "type": kind, "data": what }).to_string()).await.is_ok(),
        }
    }

    async fn gone(&self) {
        match self {
            Self::Whole(_) => std::future::pending().await,
            Self::Live(sender) => sender.closed().await,
        }
    }
}

/// What is needed until the model has answered.
struct Work {
    this: Use,
    model: String,
    hidden: bool,
    /// About how many tokens it was sent.
    read: u64,
}

impl Work {
    /// Shows the answer to `messages` as it comes, and writes down what it cost,
    /// also when nobody listens any more.
    async fn run(&self, provider: &Value, messages: &[Value], most: u64, listener: &mut Listener) -> Result<Value, String> {
        let service = service(provider);
        let request = self.this.app.ai.chat(&service, &self.model, messages, most, matches!(listener, Listener::Live(_)));
        let chat = tokio::select! {
            chat = request => chat,
            () = listener.gone() => {
                self.this.count(&self.model, [self.read, 0], None).await;
                Err("nobody listens".into())
            }
        };
        match chat {
            Ok(mut chat) => self.follow(&mut chat, listener).await,
            Err(why) => {
                self.this.note("error", Some("PROVIDER_ERROR")).await;
                Err(why)
            }
        }
    }

    async fn follow(&self, chat: &mut Chat, listener: &mut Listener) -> Result<Value, String> {
        let mut thinking = self.hidden.then(Thinking::default);
        let (mut written, mut listening) = (0, true);
        let mut failed = None;
        while listening {
            let part = match chat.next().await {
                Ok(Some(part)) => part,
                Ok(None) => break,
                Err(why) => {
                    failed = Some(why);
                    break;
                }
            };
            written += length(&part);
            if written > MAX_SAID {
                break;
            }
            let part = match &mut thinking {
                Some(thinking) => thinking.push(&part),
                None => part,
            };
            if !part.is_empty() {
                listening = listener.tell("text_delta", part.into()).await;
            }
        }
        if let Some(rest) = thinking.map(Thinking::finish).filter(|rest| listening && failed.is_none() && !rest.is_empty()) {
            listener.tell("text_delta", rest.into()).await;
        }
        let known = |count: u64, guess: u64| if count > 0 { count } else { guess };
        let used = [known(chat.usage[0], self.read), known(chat.usage[1], tokens(written))];
        if failed.is_none() || written > 0 {
            self.this.count(&self.model, used, None).await;
        }
        if let Some(why) = failed {
            self.this.note("error", Some("PROVIDER_ERROR")).await;
            return Err(why);
        }
        self.this.note("ok", None).await;
        Ok(json!({ "prompt_tokens": used[0], "completion_tokens": used[1] }))
    }
}

pub async fn embed(State(app): State<Shared>, caller: Caller, headers: HeaderMap, body: Spoken) -> Answer {
    let this = Use::begin(app, caller, &headers, "embed").await?;
    let body = body.or_empty().value()?;
    let Some(texts) = body["texts"].as_array().filter(|texts| !texts.is_empty()) else {
        return invalid("texts[] is required and must be non-empty");
    };
    let most = number("DOABLE_APP_AI_MAX_EMBED_BATCH", 100);
    if texts.len() as u64 > most {
        return invalid(&format!("texts[] exceeds {most}"));
    }
    let most = number("DOABLE_APP_AI_MAX_EMBED_CHARS", 8_192);
    let mut read = 0;
    for text in texts {
        let Some(text) = text.as_str() else { return invalid("texts[] entries must be strings") };
        let length = length(text);
        if length as u64 > most {
            return invalid(&format!("texts[] entry exceeds {most} chars"));
        }
        read += tokens(length);
    }
    this.check_enabled()?;

    let [given, model] = ["embedding_provider_id", "embedding_model"].map(|name| this.text(name));
    let Some((provider, model)) = embedder(&this.app, this.caller.workspace, given, model).await? else {
        let why = "No embedding provider configured. Set one in /setup or /admin/ai-settings.";
        return deny(503, "EMBEDDING_NOT_CONFIGURED", why);
    };
    this.check_budget(read).await?;
    let Ok(_turn) = this.app.ai.chats.try_acquire() else {
        return deny(503, "PROVIDER_ERROR", "Too many apps use the AI at the moment. Try again shortly.");
    };
    let mut result = match this.app.ai.embed(&service(&provider), &model, &body["texts"]).await {
        Ok(result) => result,
        Err(why) => {
            this.note("error", Some("PROVIDER_ERROR")).await;
            let error = json!({ "code": "PROVIDER_ERROR", "message": why });
            return answer(503, json!({ "ok": false, "error": error, "elapsed_ms": this.elapsed() }));
        }
    };
    let read = result["usage"]["prompt_tokens"].as_u64().filter(|count| *count > 0).unwrap_or(read);
    let vectors: Vec<Value> = match result["data"].take() {
        Value::Array(list) => list.into_iter().map(|mut one| match one["embedding"].take() {
            Value::Null => json!([]),
            vector => vector,
        }).collect(),
        _ => Vec::new(),
    };
    let size = vectors.first().and_then(Value::as_array).map_or_else(vector_size, Vec::len);
    this.count(&model, [read, 0], Some(size)).await;
    this.note("ok", None).await;
    let elapsed = this.elapsed();
    answer(200, json!({ "ok": true, "vectors": vectors, "model": model, "dimensions": size, "elapsed_ms": elapsed }))
}
