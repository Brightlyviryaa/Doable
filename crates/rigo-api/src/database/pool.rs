//! The programs that the databases of apps run in, one for each app that uses
//! its own. They ask PGlite, which needs Node.

use std::{
    collections::HashMap,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use rigo_vault::JailedProcess;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout},
    sync::{Notify, mpsc, oneshot},
    time::{sleep, timeout},
};
use uuid::Uuid;

use super::{number, statements};
use crate::{
    limits::{DATABASE_START, DATABASE_STOP, MAX_LINE},
    preview::{
        Previews,
        owners::Part,
        program::Program,
    },
};

const ENGINE: &str = include_str!("engine.js");

struct Asked {
    line: String,
    limit: Duration,
    answer: oneshot::Sender<Result<Value, String>>,
}

/// A database that is used, or was a moment ago.
struct Used {
    asks: mpsc::Sender<Asked>,
    stop: Arc<Notify>,
    busy: Arc<AtomicBool>,
    last: Instant,
}

struct Shared {
    previews: Arc<Previews>,
    projects: PathBuf,
    /// Where PGlite is.
    code: PathBuf,
    used: Mutex<HashMap<Uuid, Used>>,
}

pub struct Databases(Arc<Shared>);

/// The program of one database, while it runs.
struct Engine {
    process: JailedProcess,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

fn refused(code: &str, message: &str) -> Value {
    json!({ "ok": false, "error": { "code": code, "message": message } })
}

impl Databases {
    pub fn new(previews: Arc<Previews>, projects: PathBuf, code: PathBuf) -> Self {
        Self(Arc::new(Shared { previews, projects, code, used: Mutex::default() }))
    }

    /// What the database of a project answers, which can be that something is
    /// wrong with the question. It is started when it has to be.
    pub async fn ask(&self, project: Uuid, request: &Value) -> Result<Value, String> {
        let sql = request["sql"].as_str().unwrap_or_default();
        let is_query = request["op"] == "query";
        let checked = if is_query { statements::query(sql) } else { statements::exec(sql).map(|()| (sql, false)) };
        let (sql, reads) = match checked {
            Ok(checked) => checked,
            Err(why) => return Ok(refused("FORBIDDEN_STMT", &why)),
        };
        let elevated = request["elevated"] == true;
        if elevated && !reads {
            return Ok(refused("FORBIDDEN_STMT", "Admins can only read the rows of others"));
        }
        let most = request["row_cap"].as_u64().unwrap_or_else(|| number("DOABLE_APP_DB_ROW_CAP", 10_000));
        let sql = if reads {
            // One more, to know that there are more. A comment can be at the end.
            format!("SELECT * FROM ({sql}\n) AS _rowcap_guard LIMIT {}", most.saturating_add(1))
        } else {
            sql.to_owned()
        };
        let mut line = json!({
            "op": request["op"], "sql": sql, "params": request["params"].as_array().cloned().unwrap_or_default(),
            "user": request["app_user_id"].as_str().unwrap_or_default(), "elevated": elevated, "reads": reads, "most": most,
        })
        .to_string();
        line.push('\n');
        let limit = Duration::from_millis(request["timeout_ms"].as_u64().unwrap_or(30_000));
        let (answer, answered) = oneshot::channel();
        self.0.send(project, Asked { line, limit, answer })?;
        answered.await.map_err(|_| "The database stopped".to_owned())?
    }

    /// Closes the database of a project, and waits for it.
    pub async fn stop(&self, project: Uuid) {
        let asks = {
            let used = self.0.used.lock();
            let Some(used) = used.get(&project) else { return };
            used.stop.notify_one();
            used.asks.clone()
        };
        if timeout(DATABASE_STOP * 2, asks.closed()).await.is_err() {
            tracing::warn!("the database of project {project} is still used");
        }
    }

    pub async fn stop_all(&self) {
        let all: Vec<_> = self.0.used.lock().keys().copied().collect();
        futures_util::future::join_all(all.into_iter().map(|project| self.stop(project))).await;
    }

    pub fn count(&self) -> usize {
        self.0.used.lock().len()
    }
}

impl Shared {
    fn send(self: &Arc<Self>, project: Uuid, asked: Asked) -> Result<(), String> {
        let mut all = self.used.lock();
        if !all.contains_key(&project) {
            if all.len() as u64 >= number("DOABLE_APP_DB_MAX_WORKERS", 32) {
                let idle = all.values().filter(|used| used.asks.capacity() == used.asks.max_capacity() && !used.busy.load(Relaxed));
                // It is gone in a moment.
                idle.min_by_key(|used| used.last).ok_or("Too many databases are in use")?.stop.notify_one();
            }
            let depth = usize::try_from(number("DOABLE_APP_DB_QUEUE_DEPTH", 16)).unwrap_or(16).max(1);
            let (asks, asked) = mpsc::channel(depth);
            let used = Used { asks, stop: Arc::default(), busy: Arc::default(), last: Instant::now() };
            tokio::spawn(self.clone().keep(project, asked, used.stop.clone(), used.busy.clone()));
            all.insert(project, used);
        }
        let used = all.get_mut(&project).ok_or("no database")?;
        used.last = Instant::now();
        used.asks.try_send(asked).map_err(|_| "Too many questions wait for this database".to_owned())
    }

    /// Answers what is asked of one database, one after the other.
    async fn keep(self: Arc<Self>, project: Uuid, mut asks: mpsc::Receiver<Asked>, stop: Arc<Notify>, busy: Arc<AtomicBool>) {
        let idle = Duration::from_millis(number("DOABLE_APP_DB_IDLE_MS", 600_000));
        let mut engine = None;
        loop {
            let asked = tokio::select! {
                biased;
                () = stop.notified() => None,
                asked = asks.recv() => asked,
                () = sleep(idle), if !idle.is_zero() => None,
            };
            if let Some(asked) = asked {
                busy.store(true, Relaxed);
                let answer = self.answer(project, &mut engine, &asked).await;
                busy.store(false, Relaxed);
                // Nobody may wait for it any more.
                let _ = asked.answer.send(answer);
                continue;
            }
            self.close(project, engine.take()).await;
            let mut all = self.used.lock();
            // Nobody can ask while this is locked.
            if asks.is_empty() {
                all.remove(&project);
                return;
            }
        }
    }

    async fn close(&self, project: Uuid, engine: Option<Engine>) {
        let owners = &self.previews.owners;
        if let Some(Engine { mut process, input, .. }) = engine {
            // The end of its input makes it close the database.
            drop(input);
            let _ = timeout(DATABASE_STOP, process.wait()).await;
            owners.end(process, project).await;
        }
        owners.release(project, Part::Data);
    }

    async fn answer(&self, project: Uuid, engine: &mut Option<Engine>, asked: &Asked) -> Result<Value, String> {
        let running = match engine {
            Some(running) => running,
            None => match self.start(project).await {
                Ok(started) => engine.insert(started),
                Err(why) => {
                    self.close(project, None).await;
                    tracing::warn!("the database of project {project} did not start: {why}");
                    return Err(why);
                }
            },
        };
        let work = async {
            running.input.write_all(asked.line.as_bytes()).await.map_err(|error| error.to_string())?;
            running.read().await
        };
        match timeout(asked.limit, work).await {
            Ok(Ok(answer)) => Ok(answer),
            // PGlite cannot be interrupted, so it has to start again.
            Err(_) => {
                self.kill(project, engine.take()).await;
                Ok(refused("TIMEOUT", &format!("The database did not answer within {} ms", asked.limit.as_millis())))
            }
            Ok(Err(why)) => {
                self.kill(project, engine.take()).await;
                Ok(refused("WORKER_CRASHED", &why))
            }
        }
    }

    async fn kill(&self, project: Uuid, engine: Option<Engine>) {
        if let Some(Engine { mut process, .. }) = engine {
            process.kill();
            self.previews.owners.end(process, project).await;
        }
    }

    async fn start(&self, project: Uuid) -> Result<Engine, String> {
        let root = self.projects.join(project.to_string());
        if !root.is_dir() {
            return Err("The project has no files".into());
        }
        let text = |error: std::io::Error| error.to_string();
        // It can have a link in their place.
        let (folder, data) = (root.join(".doable"), root.join(".doable/app.db"));
        for place in [&folder, &data] {
            match std::fs::symlink_metadata(place) {
                Ok(found) if found.is_dir() => {}
                Ok(_) => return Err(format!("{} is not a folder", place.display())),
                Err(_) => std::fs::create_dir(place).map_err(text)?,
            }
        }
        let owners = &self.previews.owners;
        let owner = owners.of(project, &root, Part::Data).await;
        if let Some(owner) = owner {
            pass(&root, owner);
            owners.give(&folder, owner).await?;
        }
        let code = std::fs::canonicalize(&self.code).map_err(|error| format!("PGlite is not installed: {}: {error}", self.code.display()))?;
        let most = number("DOABLE_APP_DB_RESPONSE_MAX_BYTES", 8 << 20);
        let args = ["-e", ENGINE, &code.to_string_lossy(), &data.to_string_lossy(), &most.to_string()].map(str::to_owned).into();
        // Nothing but this, and no other programs.
        let options = format!(
            "--max-old-space-size=512 --permission --allow-fs-read={} --allow-fs-read={folder} --allow-fs-write={folder}",
            code.display(), folder = folder.display()
        );
        let env = [("NODE_OPTIONS".to_owned(), options)].into();
        let program = Program { part: Part::Data, project, folder: &folder, workspace: "", owner, args, env };
        let mut process = program.start_here(&self.previews).await?;
        let (Some(input), Some(output)) = (process.take_stdin(), process.take_stdout()) else {
            return Err("the program has no input".into());
        };
        let said = Arc::new(Mutex::new(String::new()));
        if let Some(errors) = process.take_stderr() {
            tokio::spawn(listen(project, errors, said.clone()));
        }
        let mut engine = Engine { process, input, output: BufReader::new(output) };
        let ready = timeout(DATABASE_START, engine.read()).await.unwrap_or_else(|_| Err("it took too long".into()));
        if let Err(why) = ready {
            self.kill(project, Some(engine)).await;
            let said = std::mem::take(&mut *said.lock());
            return Err(if said.is_empty() { why } else { format!("{why}: {said}") });
        }
        Ok(engine)
    }
}

/// Lets this user go through a folder, which it may not have.
fn pass(folder: &Path, owner: u32) {
    if let Ok(found) = std::fs::metadata(folder)
        && found.uid() != owner
        && found.mode() & 1 == 0
    {
        let _ = std::fs::set_permissions(folder, PermissionsExt::from_mode(found.mode() & 0o7777 | 1));
    }
}

/// Keeps the last thing that it said about itself.
async fn listen(project: Uuid, errors: impl tokio::io::AsyncRead + Unpin, said: Arc<Mutex<String>>) {
    let mut errors = BufReader::new(errors);
    loop {
        let mut line = Vec::new();
        match (&mut errors).take(MAX_LINE as u64).read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let line = String::from_utf8_lossy(&line).trim().to_owned();
        tracing::debug!("the database of project {project} says: {line}");
        *said.lock() = line;
    }
}

impl Engine {
    async fn read(&mut self) -> Result<Value, String> {
        // It has a limit itself, which characters outside of ASCII do not count for.
        let most = number("DOABLE_APP_DB_RESPONSE_MAX_BYTES", 8 << 20).saturating_add(1024);
        let mut line = Vec::new();
        (&mut self.output).take(most).read_until(b'\n', &mut line).await.map_err(|error| error.to_string())?;
        if line.is_empty() {
            return Err("The database stopped".into());
        }
        serde_json::from_slice(&line).map_err(|error| format!("the database said something else: {error}"))
    }
}
