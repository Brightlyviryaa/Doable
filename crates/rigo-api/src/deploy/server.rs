//! Servers of published projects, which some frameworks need. systemd runs them
//! if this program may tell it to. If not, they run on their own as the user of
//! the project, also while this program is started again.

use std::{
    collections::HashMap,
    fs,
    io::{Read, Seek, SeekFrom, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

use futures_util::StreamExt;
use indexmap::IndexMap;
use serde_json::{Value, json};
use tokio::{net::TcpStream, process::Command, task::spawn_blocking, time::{sleep, timeout}};
use uuid::Uuid;

use super::{Kind, Log, Project, Publish, Refused, copy::{self, Copied, Copy}};
use crate::{
    Shared,
    limits::{HEALTH_TIMEOUT, MAX_RESTARTS, MAX_SERVER_LOG, NEEDS_TIMEOUT, PREVIEW_STOP, SERVER_CHECK, SERVER_START, SYSTEM_TIMEOUT},
    params,
    preview::{owners::Part, program::environment, variables},
    redact,
    run::{run, run_with},
    sandbox::OWNERS,
};

const TANSTACK: &str = include_str!("tanstack.mjs");
/// Where the server and all that it needs is, in the folder of the project.
const FOLDER: &str = "dist-server";
/// The ports that they listen on, only for this machine.
const PORTS: std::ops::RangeInclusive<u16> = 30_000..=39_999;
/// Servers without systemd are kept in the database as this, a name and a number.
const OWN: &str = "doable-proc:";

/// The server of a project, or what one needs.
pub(crate) struct Server {
    project: Uuid,
    workspace: String,
    pub subdomain: String,
    /// Which variables it gets.
    target: String,
    user: Option<Uuid>,
    port: Option<u16>,
    /// Which of the kinds, and where to find it.
    unit: Option<String>,
    /// Where it may connect to.
    hosts: Vec<String>,
    state: String,
}

impl Server {
    pub async fn find(app: &Shared, project: Uuid) -> Result<Option<Self>, String> {
        const QUERY: &str = "
            SELECT p.workspace_id, p.subdomain, r.listen_addr, r.systemd_unit, r.state, to_jsonb(r.egress_hosts) AS hosts,
              d.environment::text AS target, d.deployed_by
            FROM projects p LEFT JOIN project_runtime r ON r.project_id = p.id
            LEFT JOIN LATERAL (SELECT environment, deployed_by FROM deployments WHERE project_id = p.id AND status = 'live'
              ORDER BY created_at DESC LIMIT 1) d ON true
            WHERE p.id = $1 AND p.subdomain <> ''";
        let Some(row) = app.db.one(QUERY, params![project]).await.map_err(|error| format!("{error:#}"))? else { return Ok(None) };
        let text = |name: &str| row[name].as_str().map(str::to_owned);
        Ok(Some(Self {
            project,
            workspace: text("workspace_id").unwrap_or_default(),
            subdomain: text("subdomain").unwrap_or_default(),
            target: text("target").unwrap_or_else(|| "production".into()),
            user: row["deployed_by"].as_str().and_then(|id| id.parse().ok()),
            port: port_of(&row["listen_addr"]),
            unit: text("systemd_unit"),
            hosts: row["hosts"].as_array().into_iter().flatten().filter_map(|host| host.as_str().map(str::to_owned)).collect(),
            state: text("state").unwrap_or_default(),
        }))
    }

    fn folder(&self, app: &Shared) -> PathBuf {
        app.projects.join(self.project.to_string()).join(FOLDER)
    }

    /// Its own port, or one that is free.
    async fn port(&self, app: &Shared) -> Result<u16, String> {
        if let Some(port) = self.port {
            return Ok(port);
        }
        const QUERY: &str = "SELECT listen_addr FROM project_runtime WHERE listen_addr IS NOT NULL";
        let rows = app.db.all(QUERY, &[]).await.map_err(|error| format!("{error:#}"))?;
        let used: Vec<_> = rows.iter().filter_map(|row| port_of(&row["listen_addr"])).collect();
        let is_free = |port: &u16| !used.contains(port) && TcpListener::bind((Ipv4Addr::LOCALHOST, *port)).is_ok();
        PORTS.into_iter().find(is_free).ok_or_else(|| "All ports for servers are in use".into())
    }

    /// What it finds in its environment.
    async fn env(&self, app: &Shared, port: u16) -> IndexMap<String, String> {
        let next = self.folder(app).join("server.js").is_file();
        let own = variables::read(app, &self.workspace, self.project, self.user, &self.target, next).await;
        let mut env = own.unwrap_or_else(|error| {
            tracing::warn!("the variables of project {} cannot be read: {error:?}", self.project);
            IndexMap::new()
        });
        let options = format!("--max-old-space-size=448 {}", env.get("NODE_OPTIONS").map_or("", String::as_str));
        env.insert("NODE_OPTIONS".into(), options.trim().into());
        let project = self.project.to_string();
        let port = port.to_string();
        let origin = format!("http://{}", app.sites.publishing.api);
        for (name, value) in [
            ("NODE_ENV", "production"), ("PORT", &*port), ("HOST", "127.0.0.1"), ("HOSTNAME", "127.0.0.1"), ("DOABLE_PROJECT_ID", &*project),
            ("DOABLE_PROJECT_SLUG", &*self.subdomain), ("DOABLE_API_ORIGIN", &*origin),
        ] {
            env.insert(name.into(), value.into());
        }
        if std::env::var("BUILD_HTTP_PROXY").is_ok_and(|proxy| !proxy.is_empty()) {
            // Without this, Node does not use a proxy.
            env.insert("NODE_USE_ENV_PROXY".into(), "1".into());
        }
        env
    }

    /// Starts it and waits until it listens. Returns how it is found again.
    async fn start(&self, app: &Shared, port: u16) -> Result<String, String> {
        let folder = self.folder(app);
        let entry = ["server.js", "index.mjs"].iter().find(|name| folder.join(name).is_file()).ok_or("There is no server to start")?;
        let entry = folder.join(entry);
        let place = folder.parent().unwrap_or(&folder);
        let owners = &app.previews.owners;
        let owner = owners.of(self.project, place, Part::Site).await;
        if let Some(uid) = owner {
            owners.give(place, uid).await?;
        }
        let env = self.env(app, port).await;
        match owner.filter(|_| has_systemd()) {
            Some(owner) => self.start_unit(owner, &folder, &entry, env, port).await,
            None => self.start_alone(app, owner, &entry, env, port).await,
        }
    }

    async fn start_unit(&self, owner: u32, folder: &Path, entry: &Path, env: IndexMap<String, String>, port: u16) -> Result<String, String> {
        let (name, unit) = (&self.subdomain, format!("doable-app@{}.service", self.subdomain));
        let error = |error: std::io::Error| format!("cannot write the settings of {unit}: {error}");
        fs::create_dir_all("/etc/doable/apps").map_err(error)?;
        let file = format!("/etc/doable/apps/{name}.env");
        let _ = fs::remove_file(&file);
        let mut out = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&file).map_err(error)?;
        out.write_all(env_file(&environment(env)).as_bytes()).map_err(error)?;
        let settings = format!("/etc/systemd/system/{unit}.d");
        fs::create_dir_all(&settings).map_err(error)?;
        let level = std::env::var("DOABLE_HARDENING").unwrap_or_default();
        fs::write(format!("{settings}/override.conf"), override_of(&level, owner, folder, entry, &self.hosts)).map_err(error)?;
        system("systemctl", &["daemon-reload"]).await?;
        system("systemctl", &["enable", "--", &unit]).await?;
        // It may have failed too often to be started again.
        let _ = system("systemctl", &["reset-failed", "--", &unit]).await;
        system("systemctl", &["restart", "--", &unit]).await?;
        let start = Instant::now();
        while !listens(port).await {
            if start.elapsed() > SERVER_START {
                let said = system("journalctl", &["-u", &unit, "-n", "20", "--no-pager", "-o", "cat"]).await.unwrap_or_default();
                let _ = system("systemctl", &["disable", "--now", "--", &unit]).await;
                return Err(silent(&said));
            }
            sleep(Duration::from_millis(200)).await;
        }
        Ok(unit)
    }

    async fn start_alone(&self, app: &Shared, owner: Option<u32>, entry: &Path, env: IndexMap<String, String>, port: u16) -> Result<String, String> {
        if listens(port).await {
            return Err(format!("Something else listens on port {port}"));
        }
        let env = environment(env);
        let folder = self.folder(app);
        let args = vec![entry.to_string_lossy().into_owned()];
        let (program, args) = match owner {
            Some(owner) => app.previews.owners.command(owner, (self.project, folder.parent().unwrap_or(&folder), Part::Site), &args, &env).await?,
            None => ("node".into(), args),
        };
        let file = log_file(app, self.project);
        let error = |error: std::io::Error| format!("cannot start the server: {error}");
        fs::create_dir_all(&app.sites.logs).map_err(error)?;
        let _ = fs::remove_file(&file);
        let log = fs::OpenOptions::new().create(true).append(true).mode(0o600).open(&file).map_err(error)?;
        let mut child = Command::new(program)
            .args(args)
            .current_dir(&folder)
            .env_clear()
            .envs(&env)
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(error)?)
            .stderr(log)
            .process_group(0)
            .spawn()
            .map_err(error)?;
        let id = child.id().ok_or("the server stopped at once")?;
        let start = Instant::now();
        let why = loop {
            if let Ok(Some(_)) = child.try_wait() {
                break true;
            }
            if listens(port).await {
                break false;
            }
            if start.elapsed() > SERVER_START {
                app.previews.owners.signal(owner, self.project, id, true).await;
                break true;
            }
            sleep(Duration::from_millis(200)).await;
        };
        // Somebody has to hear of its end, or the system keeps it.
        tokio::spawn(async move { child.wait().await });
        if why { Err(silent(&said(app, self.project, 20))) } else { Ok(format!("{OWN}{}:{id}", self.subdomain)) }
    }

    /// Stops what runs. Its settings go too if it is not started again.
    async fn stop(&self, app: &Shared, for_good: bool) -> Result<(), String> {
        let Some(unit) = &self.unit else { return Ok(()) };
        if let Some(name) = unit.strip_prefix("doable-app@").and_then(|unit| unit.strip_suffix(".service")) {
            // One that is not there does not have to be stopped.
            if let Err(why) = system("systemctl", &["disable", "--now", "--", unit]).await
                && system("systemctl", &["is-active", "--", unit]).await.is_ok()
            {
                return Err(why);
            }
            if for_good && !name.contains('/') {
                let _ = fs::remove_file(format!("/etc/doable/apps/{name}.env"));
                let _ = fs::remove_dir_all(format!("/etc/systemd/system/{unit}.d"));
                let _ = system("systemctl", &["daemon-reload"]).await;
            }
        } else if let Some(id) = process(unit, &self.folder(app)) {
            let owners = &app.previews.owners;
            let owner = owners.now(self.project).or_else(|| user_of(id));
            owners.signal(owner, self.project, id, false).await;
            let start = Instant::now();
            while process(unit, &self.folder(app)).is_some() && start.elapsed() < PREVIEW_STOP {
                sleep(Duration::from_millis(50)).await;
            }
            // Also what it started and left behind.
            owners.signal(owner, self.project, id, true).await;
        }
        app.previews.owners.release(self.project, Part::Site);
        if for_good {
            let _ = fs::remove_file(log_file(app, self.project));
        }
        Ok(())
    }

    /// Stops it for good. The project may be gone already.
    pub async fn remove(&self, app: &Shared) -> Result<(), String> {
        let _held = app.sites.servers.lock().await;
        self.stop(app, true).await?;
        let folder = self.folder(app);
        if !folder.exists() {
            return Ok(());
        }
        // Some files are those of the user of the project.
        let (owners, project) = (&app.previews.owners, folder.parent().unwrap_or(&folder));
        owners.take_back(project).await;
        let removed = copy::remove(&folder).map_err(|error| error.to_string());
        if let Some(owner) = owners.now(self.project) {
            owners.give(project, owner).await?;
        }
        removed
    }

    /// Writes down how it runs now.
    async fn keep(&self, app: &Shared, framework: &str, port: u16, unit: &str, fails: i64) -> Result<(), String> {
        const QUERY: &str = "
            INSERT INTO project_runtime (project_id, framework_id, runtime_kind, listen_kind, listen_addr, systemd_unit, state,
              last_started_at, last_active_at, updated_at)
            VALUES ($1, $2, 'process', 'tcp-port', $3, $4, 'running', now(), now(), now())
            ON CONFLICT (project_id) DO UPDATE SET framework_id = coalesce(nullif($2, ''), project_runtime.framework_id),
              runtime_kind = 'process', listen_kind = 'tcp-port', listen_addr = excluded.listen_addr, systemd_unit = excluded.systemd_unit,
              state = 'running', last_started_at = now(), last_active_at = now(), updated_at = now(), needs_restart = false, fail_count = $5::int";
        let row = params![self.project, framework, format!("127.0.0.1:{port}"), unit, fails as i32];
        app.db.all(QUERY, row).await.map(|_| ()).map_err(|error| format!("{error:#}"))
    }

    async fn restart(&self, app: &Shared, fails: i64) -> Result<(), String> {
        self.stop(app, false).await?;
        let port = self.port(app).await?;
        let started = self.start(app, port).await;
        match &started {
            Ok(unit) => self.keep(app, "", port, unit, fails).await,
            Err(why) => {
                self.failed(app, fails).await?;
                Err(why.clone())
            }
        }
    }

    async fn failed(&self, app: &Shared, fails: i64) -> Result<(), String> {
        const QUERY: &str = "
            UPDATE project_runtime SET state = CASE WHEN $2::int >= $3::int THEN 'failed' ELSE 'starting' END, fail_count = $2::int,
              last_started_at = now(), updated_at = now() WHERE project_id = $1";
        app.db.all(QUERY, params![self.project, fails as i32, MAX_RESTARTS as i32]).await.map(|_| ()).map_err(|error| format!("{error:#}"))
    }
}

fn has_systemd() -> bool {
    rustix::process::geteuid().is_root() && Path::new("/run/systemd/system").is_dir()
}

async fn system(program: &str, args: &[&str]) -> Result<String, String> {
    // Servers get a while to stop.
    let done = run(Path::new("/"), program, args, SYSTEM_TIMEOUT * 3).await?;
    if done.ok { Ok(String::from_utf8_lossy(&done.out).into_owned()) } else { Err(done.error.chars().take(500).collect()) }
}

fn silent(said: &str) -> String {
    format!("The server of the project did not start.\n{}", redact::text(said.trim()))
}

fn port_of(address: &Value) -> Option<u16> {
    let address: SocketAddr = address.as_str()?.parse().ok()?;
    PORTS.contains(&address.port()).then_some(address.port())
}

async fn listens(port: u16) -> bool {
    matches!(timeout(Duration::from_secs(1), TcpStream::connect((Ipv4Addr::LOCALHOST, port))).await, Ok(Ok(_)))
}

/// The process of a server that runs on its own. After its end, another one may
/// have the same number, so it must run in the folder or have it as an argument:
/// Next.js changes its arguments, and nobody can see where `sudo` runs.
fn process(unit: &str, folder: &Path) -> Option<u32> {
    let id: u32 = unit.strip_prefix(OWN)?.rsplit(':').next()?.parse().ok().filter(|id| *id > 1)?;
    let runs_in = fs::read_link(format!("/proc/{id}/cwd")).ok();
    if runs_in.is_some() && runs_in == folder.canonicalize().ok() {
        return Some(id);
    }
    let args = fs::read(format!("/proc/{id}/cmdline")).ok()?;
    let start = format!("{}/", folder.display());
    args.split(|byte| *byte == 0).any(|arg| arg.starts_with(start.as_bytes())).then_some(id)
}

/// The user of a group of processes that `sudo` started.
fn user_of(leader: u32) -> Option<u32> {
    fs::read_dir("/proc").ok()?.flatten().find_map(|entry| {
        let text = fs::read_to_string(entry.path().join("stat")).ok()?;
        // Its name can have anything in it, also spaces.
        let group: u32 = text.rsplit(") ").next()?.split(' ').nth(2)?.parse().ok()?;
        let user = entry.metadata().ok()?.uid();
        (group == leader && OWNERS.contains(&user)).then_some(user)
    })
}

fn log_file(app: &Shared, project: Uuid) -> PathBuf {
    app.sites.logs.join(format!("{project}.log"))
}

/// The last lines of a server without systemd.
fn said(app: &Shared, project: Uuid, count: usize) -> String {
    let read = || {
        let mut file = fs::File::open(log_file(app, project))?;
        let start = file.metadata()?.len().saturating_sub(256 * 1024);
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        file.take(256 * 1024).read_to_end(&mut bytes)?;
        Ok::<_, std::io::Error>(String::from_utf8_lossy(&bytes).into_owned())
    };
    let text = read().unwrap_or_default();
    let lines: Vec<_> = text.lines().collect();
    lines[lines.len().saturating_sub(count)..].join("\n")
}

fn env_file(env: &IndexMap<String, String>) -> String {
    let line = |(name, value): (&String, &String)| {
        let value = value.replace('\\', "\\\\").replace('"', "\\\"").replace('$', "\\$").replace('`', "\\`");
        format!("{name}=\"{value}\"\n")
    };
    env.iter().map(line).collect()
}

/// What systemd does differently for this server than the template says.
fn override_of(level: &str, owner: u32, folder: &Path, entry: &Path, hosts: &[String]) -> String {
    let path = |path: &Path| path.display().to_string().replace('%', "%%");
    let (folder, entry) = (path(folder), path(entry));
    // An empty value removes those of the template.
    let mut text = format!(
        "[Service]\nWorkingDirectory={folder}\nExecStart=\nExecStart=/usr/bin/node {entry}\nMemoryMax=512M\nCPUQuota=50%\nTasksMax=256\n\
         DynamicUser=no\nUser={owner}\nGroup={owner}\nReadWritePaths=\n"
    );
    let level = level.to_lowercase();
    let mut set = |names: &[&str], value: &str| {
        for name in names {
            text.push_str(&format!("{name}={value}\n"));
        }
    };
    let off = level == "off";
    if off {
        set(&["ProtectSystem", "NoNewPrivileges", "PrivateTmp"], "no");
        set(&["IPAddressDeny", "IPAddressAllow"], "");
    } else {
        set(&["ReadWritePaths"], &folder);
        set(&["NoNewPrivileges", "PrivateTmp"], "yes");
        set(&["ProtectSystem"], "strict");
        set(&["IPAddressDeny"], "any");
        set(&["IPAddressAllow"], "localhost");
        let is_host = |host: &&String| host.chars().all(|c| c.is_ascii_alphanumeric() || ".-:/".contains(c));
        for host in hosts.iter().filter(is_host) {
            set(&["IPAddressAllow"], host);
        }
    }
    let kernel = [
        "PrivateUsers", "PrivateDevices", "ProtectKernelTunables", "ProtectKernelModules", "ProtectKernelLogs", "ProtectControlGroups",
        "ProtectClock", "ProtectHostname", "RestrictRealtime", "LockPersonality", "RestrictSUIDSGID", "RemoveIPC",
    ];
    if off || level == "relaxed" {
        set(&kernel, "no");
        set(&["ProtectProc"], "default");
        set(&["ProcSubset"], "all");
        set(&["RestrictNamespaces"], "no");
        set(&["SystemCallFilter", "RestrictAddressFamilies"], "");
    } else {
        set(&kernel, "yes");
        set(&["ProtectProc"], "invisible");
        set(&["ProcSubset"], "pid");
        set(&["RestrictNamespaces"], "~user");
        set(&["RestrictAddressFamilies"], "AF_UNIX AF_INET AF_INET6");
        set(&["SystemCallFilter"], "~@clock @cpu-emulation @debug @module @mount @obsolete @raw-io @reboot @swap @privileged");
        set(&["SystemCallArchitectures"], "native");
    }
    text
}

/// Copies what the server needs into a folder of its own.
fn stage(project: &Project, new: &Path, key: Option<&str>) -> std::io::Result<Vec<Copied>> {
    copy::remove(new)?;
    let from = |name: &str| project.folder.join(name);
    let mut copy = Copy::new(&project.folder, true)?;
    let parts: &[_] = match project.kind {
        Kind::Next => &[(".next/standalone", ""), (".next/static", ".next/static"), ("public", "public")],
        _ => &[("dist", "dist")],
    };
    let mut copied = Vec::new();
    for (name, to) in parts {
        if from(name).exists() {
            let files = copy.all(&from(name), &new.join(to))?;
            let named = files.into_iter().map(|file| Copied { name: Path::new(to).join(&file.name).to_string_lossy().into_owned(), ..file });
            copied.extend(named.filter(|file| !file.name.starts_with("node_modules/")));
        }
    }
    if project.kind == Kind::Tanstack {
        fs::write(new.join("index.mjs"), TANSTACK)?;
        for name in ["package.json", "package-lock.json"] {
            if let Some(path) = crate::files::inside(&project.folder, name) {
                fs::write(new.join(name), fs::read(path)?)?;
            }
        }
        if let Some(key) = key {
            fs::write(new.join(".doable-data-token"), key)?;
        }
    }
    Ok(copied)
}

/// The packages that the server imports while it runs.
async fn install(folder: &Path) -> Result<(), String> {
    let args = ["install", "--omit=dev", "--ignore-scripts", "--legacy-peer-deps", "--no-audit", "--no-fund"];
    let done = run_with(folder, "npm", &args, &[("FORCE_COLOR", "0")], NEEDS_TIMEOUT).await?;
    if done.ok { Ok(()) } else { Err(format!("npm install failed:\n{}", done.error)) }
}

/// Starts what was built in the place of what runs. If it does not start, the
/// old one is started again.
pub(super) async fn publish(
    app: &Shared, publish: &Publish, project: &Project, (subdomain, host): (&str, &str), key: Option<String>, log: &Log,
) -> Result<Vec<Copied>, Refused> {
    let place = |name: &str| project.folder.join(format!("{FOLDER}{name}"));
    let (now, new, old) = (place(""), place(".new"), place(".old"));
    let copied = {
        let (project, new) = (project.clone(), new.clone());
        spawn_blocking(move || stage(&project, &new, key.as_deref())).await.map_err(|error| error.to_string())?
    };
    let copied = copied.map_err(|error| format!("Failed to copy the server: {error}"))?;
    if project.kind == Kind::Tanstack {
        log.say("Installing the packages of the server...");
        install(&new).await?;
    }

    let _held = app.sites.servers.lock().await;
    let mut server = Server::find(app, publish.project).await?.ok_or_else(|| "The project is gone".to_owned())?;
    let before = server.unit.is_some() && server.state != "stopped";
    server.stop(app, false).await?;
    let swap = || {
        copy::remove(&old)?;
        if now.exists() {
            fs::rename(&now, &old)?;
        }
        fs::rename(&new, &now)
    };
    swap().map_err(|error| error.to_string())?;
    let (target, user) = (server.target.clone(), server.user);
    server.target = if publish.preview { "preview" } else { "production" }.into();
    server.user = Some(publish.user);
    let port = server.port(app).await?;
    log.say("Starting the server...");
    let started = async {
        let unit = server.start(app, port).await.map_err(|why| (String::new(), why))?;
        let routed = app.sites.route(subdomain, host, port).await;
        match routed {
            Ok(true) => {}
            Ok(false) => log.say("Caddy cannot be reached, so the address does not lead to the server yet."),
            Err(why) => return Err((unit, format!("Caddy does not take the address: {why}"))),
        }
        server.keep(app, &project.framework, port, &unit, 0).await.map_err(|why| (unit, why))
    };
    if let Err((unit, why)) = started.await {
        server.unit = Some(unit).filter(|unit| !unit.is_empty());
        let _ = server.stop(app, !before).await;
        if before && old.exists() && copy::remove(&now).and_then(|()| fs::rename(&old, &now)).is_ok() {
            (server.target, server.user) = (target, user);
            let again = async { server.keep(app, "", port, &server.start(app, port).await?, 0).await };
            if let Err(error) = again.await {
                tracing::error!("the old server of project {} does not start again: {error}", publish.project);
            }
        }
        return Err(why.into());
    }
    if let Err(error) = copy::remove(&old) {
        tracing::warn!("cannot remove {}: {error}", old.display());
    }
    Ok(copied)
}

/// The project is only files now.
pub(super) async fn forget(app: &Shared, project: Uuid, subdomain: &str, framework: &str) -> Result<(), String> {
    if let Some(server) = Server::find(app, project).await? {
        server.remove(app).await?;
    }
    if let Err(error) = app.sites.forget(subdomain).await {
        tracing::warn!("cannot remove the route to project {project}: {error}");
    }
    const QUERY: &str = "
        INSERT INTO project_runtime (project_id, framework_id, runtime_kind, state, last_started_at)
        VALUES ($1, $2, 'static', 'running', now())
        ON CONFLICT (project_id) DO UPDATE SET framework_id = excluded.framework_id, runtime_kind = 'static', listen_kind = NULL,
          listen_addr = NULL, systemd_unit = NULL, state = 'running', last_started_at = now(), updated_at = now()";
    app.db.all(QUERY, params![project, framework]).await.map(|_| ()).map_err(|error| format!("{error:#}"))
}


/// Starts it again because somebody wants that.
pub async fn restart(app: &Shared, project: Uuid) -> Result<(), String> {
    let _held = app.sites.servers.lock().await;
    let server = Server::find(app, project).await?.ok_or("The project is not published")?;
    server.restart(app, 0).await
}

/// Stops it until somebody starts it again.
pub async fn stop(app: &Shared, project: Uuid) -> Result<(), String> {
    let _held = app.sites.servers.lock().await;
    let Some(server) = Server::find(app, project).await? else { return Ok(()) };
    server.stop(app, false).await?;
    const QUERY: &str = "UPDATE project_runtime SET state = 'stopped', updated_at = now() WHERE project_id = $1";
    app.db.all(QUERY, params![project]).await.map(|_| ()).map_err(|error| format!("{error:#}"))
}

/// The last lines that it said.
pub async fn lines(app: &Shared, project: Uuid, unit: &str, count: usize) -> Result<Vec<String>, String> {
    let text = if unit.starts_with(OWN) {
        said(app, project, count)
    } else {
        system("journalctl", &["-u", unit, "-n", &count.to_string(), "--no-pager", "-o", "short-iso"]).await?
    };
    Ok(text.lines().filter(|line| !line.is_empty()).map(str::to_owned).collect())
}

/// Cuts what a server said when it is too much. The server only ever adds to it.
fn cut(app: &Shared, project: Uuid) {
    let path = log_file(app, project);
    if path.metadata().is_ok_and(|found| found.len() > MAX_SERVER_LOG) {
        let last = said(app, project, 1000);
        let write = || {
            let file = fs::OpenOptions::new().append(true).open(&path)?;
            file.set_len(0)?;
            (&file).write_all((last + "\n").as_bytes())
        };
        if let Err(error) = write() {
            tracing::warn!("cannot cut {}: {error}", path.display());
        }
    }
}

/// Starts servers that stopped or do not answer, for as long as this program runs.
pub async fn watch(app: Shared) {
    let client = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).timeout(HEALTH_TIMEOUT).build();
    let Ok(client) = client else { return };
    let mut silent = HashMap::new();
    loop {
        if let Err(error) = look(&app, &client, &mut silent).await {
            tracing::warn!("cannot look after the servers of projects: {error}");
        }
        sleep(SERVER_CHECK).await;
    }
}

async fn look(app: &Shared, client: &reqwest::Client, silent: &mut HashMap<Uuid, u8>) -> Result<(), String> {
    const QUERY: &str = "
        SELECT r.project_id, r.listen_addr, r.systemd_unit, r.state, r.fail_count, p.subdomain, d.environment = 'preview' AS preview,
          r.last_started_at < now() - interval '10 minutes' AS old
        FROM project_runtime r JOIN projects p ON p.id = r.project_id
        LEFT JOIN LATERAL (SELECT environment FROM deployments WHERE project_id = p.id AND status = 'live'
          ORDER BY created_at DESC LIMIT 1) d ON true
        WHERE r.runtime_kind = 'process' AND r.systemd_unit IS NOT NULL AND r.listen_addr IS NOT NULL
          AND r.state IN ('running', 'starting', 'failed')";
    let rows = app.db.all(QUERY, &[]).await.map_err(|error| format!("{error:#}"))?;
    let id_of = |row: &Value| row["project_id"].as_str().and_then(|id| id.parse::<Uuid>().ok());
    silent.retain(|project, _| rows.iter().any(|row| id_of(row) == Some(*project)));
    if rows.is_empty() {
        return Ok(());
    }
    // Caddy forgets them when it reads its file again.
    let routes = app.sites.routes().await;
    let mut asks = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        if let (Some(project), Some(port)) = (id_of(row), port_of(&row["listen_addr"])) {
            let request = client.get(format!("http://127.0.0.1:{port}/"));
            asks.push(async move { (index, project, port, request.send().await.is_ok_and(|answer| answer.status().as_u16() < 500)) });
        }
    }
    let asked: Vec<_> = futures_util::stream::iter(asks).buffer_unordered(16).collect().await;
    for (index, project, port, answers) in asked {
        let row = &rows[index];
        let [unit, subdomain] = ["systemd_unit", "subdomain"].map(|name| row[name].as_str().unwrap_or_default());
        if let Some(routes) = &routes
            && !routes.iter().any(|name| *name == format!("doable-app-{subdomain}"))
        {
            let host = app.sites.host(subdomain, row["preview"] == true);
            if let Err(error) = app.sites.route(subdomain, &host, port).await {
                tracing::warn!("cannot add the route to project {project}: {error}");
            }
        }
        let folder = app.projects.join(project.to_string()).join(FOLDER);
        let runs = process(unit, &folder);
        if let Some(owner) = runs.and_then(user_of) {
            app.previews.owners.found(project, owner, Part::Site);
        }
        if unit.starts_with(OWN) {
            cut(app, project);
        }
        let fails = row["fail_count"].as_i64().unwrap_or(0);
        if answers {
            silent.remove(&project);
            if row["state"] != "running" || (fails > 0 && row["old"] == true) {
                const WELL: &str = "
                    UPDATE project_runtime SET state = 'running', fail_count = CASE WHEN $2 THEN 0 ELSE fail_count END, updated_at = now()
                    WHERE project_id = $1 AND state IN ('running', 'starting', 'failed')";
                app.db.all(WELL, params![project, row["old"] == true]).await.map_err(|error| format!("{error:#}"))?;
            }
            continue;
        }
        let times = silent.entry(project).or_default();
        *times = times.saturating_add(1);
        let gone = unit.starts_with(OWN) && runs.is_none();
        if row["state"] == "failed" || (*times < 3 && !gone) {
            continue;
        }
        silent.remove(&project);
        let _held = app.sites.servers.lock().await;
        // It may have been published again meanwhile, or stopped.
        let Some(server) = Server::find(app, project).await?.filter(|now| now.unit.as_deref() == Some(unit)) else { continue };
        if !matches!(&*server.state, "running" | "starting") {
            continue;
        }
        if fails >= MAX_RESTARTS {
            server.failed(app, fails).await?;
        } else if let Err(error) = server.restart(app, fails + 1).await {
            tracing::warn!("the server of project {project} does not start: {error}");
        }
    }
    Ok(())
}

/// What Caddy gets for a project with a server.
pub(crate) fn route(subdomain: &str, host: &str, port: u16, api: &str) -> Value {
    let headers = json!({ "request": { "set": { "X-Forwarded-Proto": ["https"], "X-Forwarded-Host": ["{http.request.host}"] } } });
    let pass = |to: &str| json!({ "handler": "reverse_proxy", "upstreams": [{ "dial": to }], "transport": { "protocol": "http" }, "headers": headers });
    let mut own = pass(&format!("127.0.0.1:{port}"));
    // It may be starting again.
    own["load_balancing"] = json!({ "try_duration": "5s" });
    json!({
        "@id": format!("doable-app-{subdomain}"),
        "match": [{ "host": [host] }],
        "handle": [{ "handler": "subroute", "routes": [
            { "match": [{ "path": ["/__doable/*"] }], "handle": [pass(api)], "terminal": true },
            { "handle": [own] },
        ] }],
        "terminal": true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_of_systemd() {
        let (folder, entry) = (Path::new("/p/1/dist-server"), Path::new("/p/1/dist-server/server.js"));
        let hosts = ["10.0.0.1", "a\nUser=root"].map(str::to_owned);
        let text = |level: &str| override_of(level, 10_005, folder, entry, &hosts);
        for level in ["", "full", "relaxed", "off"] {
            let text = text(level);
            assert!(text.contains("ExecStart=\nExecStart=/usr/bin/node /p/1/dist-server/server.js\n"));
            assert!(text.contains("DynamicUser=no\nUser=10005\n") && !text.contains("root"));
        }
        assert!(text("full").contains("ReadWritePaths=\nReadWritePaths=/p/1/dist-server\n"));
        assert!(text("full").contains("IPAddressDeny=any\nIPAddressAllow=localhost\nIPAddressAllow=10.0.0.1\n"));
        assert!(text("").contains("PrivateUsers=yes") && text("Relaxed").contains("PrivateUsers=no"));
        assert!(text("Relaxed").contains("ProtectSystem=strict") && text("off").contains("ProtectSystem=no"));
        let env = [("A", "a \"b\" \\ $c")].map(|(name, value)| (name.to_owned(), value.to_owned()));
        assert_eq!(env_file(&env.into()), "A=\"a \\\"b\\\" \\\\ \\$c\"\n");
    }

    #[test]
    fn only_servers_of_the_project_are_known() {
        let place = tempfile::tempdir().unwrap();
        let folder = place.path().canonicalize().unwrap();
        let mut child = std::process::Command::new("sleep").arg("30").current_dir(&folder).spawn().unwrap();
        let unit = |id: u32| format!("{OWN}shop:{id}");
        assert_eq!(process(&unit(child.id()), &folder), Some(child.id()));
        // That is this test, somewhere else.
        assert_eq!(process(&unit(std::process::id()), &folder), None);
        for unit in ["doable-app@shop.service", "doable-proc:shop:1", "doable-proc:shop:", ""] {
            assert_eq!(process(unit, &folder), None);
        }
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(process(&unit(child.id()), &folder), None);
        assert_eq!(port_of(&json!("127.0.0.1:30001")), Some(30_001));
        assert_eq!(port_of(&json!("127.0.0.1:22")), None);
    }

    #[test]
    fn what_a_server_needs_is_in_one_folder() {
        let place = tempfile::tempdir().unwrap();
        let at = |name: &str| place.path().join(name);
        for name in [".next/standalone/server.js", ".next/standalone/node_modules/a/i.js", ".next/static/b.css", "public/c.png", "dist/server/server.js"] {
            crate::files::write(place.path(), name, "x").unwrap();
        }
        crate::files::write(place.path(), "package.json", "{}").unwrap();
        let project = |kind| Project { kind, ..Project::test(place.path()) };
        let files = stage(&project(Kind::Next), &at("dist-server.new"), None).unwrap();
        assert_eq!(files.iter().map(|file| &*file.name).collect::<Vec<_>>(), ["server.js", ".next/static/b.css", "public/c.png"]);
        assert!(at("dist-server.new/node_modules/a/i.js").is_file());
        stage(&project(Kind::Tanstack), &at("dist-server.new"), Some("k")).unwrap();
        assert!(!at("dist-server.new/server.js").exists() && at("dist-server.new/dist/server/server.js").is_file());
        assert!(at("dist-server.new/index.mjs").is_file() && at("dist-server.new/.doable-data-token").is_file());
    }
}
