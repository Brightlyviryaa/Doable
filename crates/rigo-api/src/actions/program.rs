//! The program that runs the code of services. It runs only while they are
//! used, as they take up to a gigabyte, and it knows none of our secrets.

use std::{
    collections::HashMap,
    env::var_os,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    time::Instant,
};

use parking_lot::Mutex;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{Mutex as Lock, OwnedSemaphorePermit, Semaphore, mpsc, oneshot},
    time::{sleep, timeout},
};

use crate::{
    limits::{MAX_ACTION_ANSWER, MAX_ACTIONS, MAX_ACTION_EVENTS, RUNNER_CALLS, RUNNER_IDLE, RUNNER_START},
    run::ENVIRONMENT,
};

const CODE: &str = include_str!("runner.js");

/// These have parts that are not JavaScript, which Node cannot keep from the
/// files of this machine, so they are in a program of their own.
const NATIVE: [&str; 1] = ["@activepieces/piece-couchbase"];

/// Whoever waits for one question to be answered.
struct Listener {
    events: mpsc::Sender<Value>,
    done: oneshot::Sender<Result<Value, String>>,
}

type Listeners = Arc<Mutex<HashMap<u64, Listener>>>;

struct Program {
    _child: Child,
    /// The only one that it may write to.
    _folder: TempDir,
    lines: mpsc::Sender<String>,
    listeners: Listeners,
    ended: Arc<AtomicBool>,
    asked: AtomicU64,
    last: Mutex<Instant>,
}

type Slot = Arc<Lock<Option<Arc<Program>>>>;

pub struct Runner {
    /// The folder with the packages.
    code: PathBuf,
    /// Whether servers in the same network may be reached.
    private: bool,
    slots: [Slot; 2],
    turns: Arc<Semaphore>,
}

pub enum Event {
    /// It asked a service something, or got an answer.
    Http(Value),
    /// It needs something, and waits for it.
    Ask(Value),
    Done(Result<Value, String>),
}

/// A question that is being answered.
pub struct Call {
    program: Arc<Program>,
    id: u64,
    events: mpsc::Receiver<Value>,
    done: oneshot::Receiver<Result<Value, String>>,
    _turn: OwnedSemaphorePermit,
}

impl Drop for Call {
    fn drop(&mut self) {
        self.program.listeners.lock().remove(&self.id);
        *self.program.last.lock() = Instant::now();
    }
}

impl Call {
    pub async fn next(&mut self) -> Event {
        tokio::select! {
            biased;
            Some(mut event) = self.events.recv() => match event["http"].take() {
                Value::Null => Event::Ask(event),
                http => Event::Http(http),
            },
            done = &mut self.done => Event::Done(done.unwrap_or_else(|_| Err("The services stopped".into()))),
        }
    }

    pub async fn reply(&self, asked: &Value, found: Result<Value, String>) {
        let line = match found {
            Ok(value) => json!({ "ask": asked["ask"], "value": value }),
            Err(error) => json!({ "ask": asked["ask"], "error": error }),
        };
        // If it has ended, that is noticed elsewhere.
        let _ = self.program.lines.send(line.to_string()).await;
    }
}

impl Runner {
    pub fn new(code: PathBuf, private: bool) -> Self {
        Self { code, private, slots: Default::default(), turns: Arc::new(Semaphore::new(MAX_ACTIONS)) }
    }

    pub fn is_installed(&self, package: &str) -> bool {
        self.code.join("node_modules").join(package).exists()
    }

    fn slot(&self, package: &str) -> &Slot {
        &self.slots[usize::from(NATIVE.contains(&package))]
    }

    pub async fn ask(&self, package: &str, mut question: Value) -> Result<Call, String> {
        let turn = self.turns.clone().acquire_owned().await.map_err(|error| error.to_string())?;
        let program = self.program(package).await?;
        let id = program.asked.fetch_add(1, Relaxed) + 1;
        let (events, listened) = mpsc::channel(MAX_ACTION_EVENTS);
        let (done, answered) = oneshot::channel();
        program.listeners.lock().insert(id, Listener { events, done });
        let call = Call { program, id, events: listened, done: answered, _turn: turn };
        // It may have ended before it knew of this one.
        if call.program.ended.load(Relaxed) {
            return Err("The services stopped".into());
        }
        question["id"] = id.into();
        question["package"] = package.into();
        let sent = call.program.lines.send(question.to_string()).await;
        sent.map_err(|_| "The services stopped".to_owned())?;
        Ok(call)
    }

    async fn program(&self, package: &str) -> Result<Arc<Program>, String> {
        let slot = self.slot(package);
        let mut held = slot.lock().await;
        if let Some(program) = &*held
            && !program.ended.load(Relaxed)
            && program.asked.load(Relaxed) < RUNNER_CALLS
        {
            return Ok(program.clone());
        }
        // Who still uses the old one keeps it until then.
        let native = NATIVE.contains(&package);
        let program = Arc::new(start(&self.code, self.private, native).await?);
        tokio::spawn(end_when_idle(Arc::downgrade(slot), Arc::downgrade(&program)));
        *held = Some(program.clone());
        Ok(program)
    }

    /// Something in it does not end, so others get a new one.
    pub async fn give_up(&self, package: &str, call: &Call) {
        let mut held = self.slot(package).lock().await;
        if held.as_ref().is_some_and(|program| Arc::ptr_eq(program, &call.program)) {
            *held = None;
        }
    }

    pub async fn stop(&self) {
        for slot in &self.slots {
            *slot.lock().await = None;
        }
    }

    /// Whether it runs, for tests.
    pub async fn is_running(&self) -> bool {
        self.slots[0].lock().await.is_some()
    }
}

async fn end_when_idle(slot: Weak<Lock<Option<Arc<Program>>>>, program: Weak<Program>) {
    loop {
        sleep(RUNNER_IDLE / 4).await;
        let Some(slot) = slot.upgrade() else { return };
        let mut held = slot.lock().await;
        let ours = held.as_ref().filter(|held| std::ptr::eq(Arc::as_ptr(held), program.as_ptr()));
        let Some(ours) = ours else { return };
        if ours.listeners.lock().is_empty() && ours.last.lock().elapsed() > RUNNER_IDLE {
            *held = None;
            return;
        }
    }
}

/// Every folder with packages that those in `code` may use.
fn readable(code: &Path) -> Vec<PathBuf> {
    let folders = code.ancestors().map(|folder| folder.join("node_modules")).filter(|folder| folder.is_dir());
    let about = code.ancestors().map(|folder| folder.join("package.json")).filter(|file| file.is_file());
    folders.chain(about).collect()
}

async fn start(code: &Path, private: bool, native: bool) -> Result<Program, String> {
    let code = std::fs::canonicalize(code).map_err(|error| format!("{}: {error}", code.display()))?;
    let folder = tempfile::Builder::new().prefix("rigo-services-").tempdir().map_err(|error| error.to_string())?;
    let mut command = Command::new("node");
    command.args(["--max-old-space-size=1536", "--permission"]);
    command.args(readable(&code).iter().map(|path| format!("--allow-fs-read={}", path.display())));
    command.args(["read", "write"].map(|what| format!("--allow-fs-{what}={}", folder.path().display())));
    if native {
        command.arg("--allow-addons");
    }
    command
        .args(["-e", CODE, "--"])
        .arg(&code)
        .args([&*MAX_ACTION_ANSWER.to_string(), if private { "private" } else { "public" }])
        .env_clear()
        .envs(ENVIRONMENT.iter().filter_map(|name| Some((name, var_os(name)?))))
        .envs([("HOME", folder.path()), ("TMPDIR", folder.path())])
        .current_dir(folder.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn().map_err(|error| format!("cannot start node: {error}"))?;
    let (Some(input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
        return Err("the program has no input".into());
    };
    let mut output = BufReader::new(output);
    match timeout(RUNNER_START, read(&mut output)).await {
        Ok(Some(said)) if said["ready"] == true => {}
        _ => return Err("The services did not start".into()),
    }
    let (lines, waiting) = mpsc::channel(16);
    let (listeners, ended) = (Listeners::default(), Arc::new(AtomicBool::new(false)));
    tokio::spawn(write(input, waiting));
    tokio::spawn(listen(output, listeners.clone(), ended.clone(), lines.downgrade()));
    let last = Mutex::new(Instant::now());
    Ok(Program { _child: child, _folder: folder, lines, listeners, ended, asked: AtomicU64::new(0), last })
}

/// Whole lines, also when who asked does not wait any more.
async fn write(mut input: ChildStdin, mut lines: mpsc::Receiver<String>) {
    while let Some(mut line) = lines.recv().await {
        line.push('\n');
        if input.write_all(line.as_bytes()).await.is_err() {
            return;
        }
    }
}

async fn read(output: &mut BufReader<ChildStdout>) -> Option<Value> {
    let mut line = Vec::new();
    output.take(MAX_ACTION_ANSWER as u64 + 1024).read_until(b'\n', &mut line).await.ok()?;
    serde_json::from_slice(&line).ok()
}

/// Gives everyone what is for them. It never waits for them, as the program
/// waits while nobody reads what it says.
async fn listen(
    mut output: BufReader<ChildStdout>,
    listeners: Listeners,
    ended: Arc<AtomicBool>,
    lines: mpsc::WeakSender<String>,
) {
    while let Some(mut said) = read(&mut output).await {
        let id = said["id"].as_u64().unwrap_or_default();
        let mut listeners = listeners.lock();
        let finished = match said["error"].as_str().map(str::to_owned) {
            Some(error) => Some(Err(error)),
            None => said.get_mut("done").map(|done| Ok(done.take())),
        };
        if let Some(finished) = finished {
            if let Some(listener) = listeners.remove(&id) {
                let _ = listener.done.send(finished);
            }
            continue;
        }
        let asked = said["ask"].clone();
        let heard = listeners.get(&id).is_some_and(|listener| listener.events.try_send(said).is_ok());
        if !heard
            && !asked.is_null()
            && let Some(lines) = lines.upgrade()
        {
            let _ = lines.try_send(json!({ "ask": asked, "error": "Nobody waits for this" }).to_string());
        }
    }
    ended.store(true, Relaxed);
    listeners.lock().clear();
}
