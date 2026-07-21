//! Runs real processes. What a sandbox can enforce differs per machine, so
//! isolation tests report when they had nothing to test.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use indexmap::IndexMap;
use rigo_vault::{
    ConfigGuard, ExecOptions, Host, JailedProcess, ResourceBackend, SpanStatus, SpawnOptions,
    StdioMode, Tracer, Vault, VaultOptions, compile_overrides, default_profile,
    process::{CaptureOptions, Captured, Overflow, capture},
    sandbox::{Sandboxes, sweep_stale_files},
};
use serde_json::json;

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let dir = std::fs::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("rigo-vault-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("project")).unwrap();
        std::fs::write(dir.join("secret"), "top secret").unwrap();
        Self(dir)
    }

    fn project(&self) -> PathBuf {
        self.0.join("project")
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn path_env() -> IndexMap<String, String> {
    [("PATH".to_owned(), std::env::var("PATH").unwrap())].into()
}

fn sh(script: &str) -> [String; 2] {
    ["-c".into(), script.into()]
}

async fn vault(backend: Option<&str>) -> Vault {
    let options = VaultOptions {
        backend: backend.map(Into::into),
        ..Default::default()
    };
    Vault::new(Host::current(), options).await
}

fn alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success()
}

async fn gone(pid: u32) -> bool {
    for _ in 0..100 {
        if !alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

async fn read_pid(file: &Path) -> u32 {
    for _ in 0..250 {
        if let Some(pid) = std::fs::read_to_string(file)
            .ok()
            .and_then(|text| text.trim().parse().ok())
        {
            return pid;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("{} was never written", file.display());
}

#[tokio::test]
async fn exec_reports_output_and_status() {
    let dir = Dir::new("exec");
    let vault = vault(Some("direct")).await;
    let mut options = ExecOptions::new(dir.project());
    options.env = path_env();
    options.env.insert("GIVEN".into(), "yes".into());
    let script = "echo out $GIVEN ${HOME:-none}; echo err >&2; exit 3";
    let result = vault.exec("sh", &sh(script), &options).await.unwrap();
    assert_eq!(result.exit_code, Some(3));
    // HOME is set for us, and must not reach the command.
    assert_eq!(result.stdout, "out yes none\n");
    assert_eq!(result.stderr, "err\n");
    assert!(!result.killed);

    let missing = vault.exec("no-such-command", &[], &options).await.unwrap();
    assert_eq!(missing.exit_code, Some(1));
    assert!(!missing.stderr.is_empty());
}

#[tokio::test]
async fn exec_timeout_ends_grandchildren_too() {
    let dir = Dir::new("timeout");
    let vault = vault(Some("direct")).await;
    let mut options = ExecOptions::new(dir.project());
    options.env = path_env();
    options.timeout = Duration::from_millis(400);
    let started = Instant::now();
    let script = "sleep 60 & echo $! > pid; echo started; sleep 60";
    let result = vault.exec("sh", &sh(script), &options).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(result.killed);
    assert_eq!(result.signal, Some("SIGKILL"));
    assert_eq!(result.exit_code, None);
    assert_eq!(result.stdout, "started\n");
    assert!(gone(read_pid(&dir.project().join("pid")).await).await);
}

#[tokio::test]
async fn background_helpers_do_not_hold_up_the_result() {
    let dir = Dir::new("background");
    let vault = vault(Some("direct")).await;
    let mut options = ExecOptions::new(dir.project());
    options.env = path_env();
    let started = Instant::now();
    let script = "sleep 60 & echo $! > pid; echo done";
    let result = vault.exec("sh", &sh(script), &options).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!((result.exit_code, result.killed), (Some(0), false));
    assert_eq!(result.stdout, "done\n");
    assert!(gone(read_pid(&dir.project().join("pid")).await).await);
}

#[tokio::test]
async fn endless_output_is_stopped() {
    let dir = Dir::new("endless");
    let vault = vault(Some("direct")).await;
    let mut options = ExecOptions::new(dir.project());
    options.env = path_env();
    let result = vault.exec("yes", &["é".into()], &options).await.unwrap();
    assert!(result.killed);
    assert_eq!(result.stdout.chars().count(), 50_000);
}

fn start(script: &str, cwd: &Path) -> JailedProcess {
    // Through the public API, with a plan that is just the shell.
    let plan = rigo_vault::sandbox::SpawnPlan::unconfined("sh", &sh(script), path_env());
    plan.start(cwd, StdioMode::Pipe).unwrap()
}

#[tokio::test]
async fn overflow_can_be_discarded_instead() {
    let dir = Dir::new("discard");
    let process = start("yes | head -c 3000000; echo end >&2", &dir.project());
    let options = CaptureOptions {
        timeout: Duration::from_secs(20),
        grace: None,
        max_bytes: 1000,
        overflow: Overflow::Discard,
    };
    let captured = capture(process, options).await.unwrap();
    assert!(captured.status.success());
    assert_eq!(captured.stdout.bytes.len(), 1000);
    assert!(captured.stdout.overflowed && !captured.stderr.overflowed);
    assert_eq!(captured.stderr.text(), "end\n");
}

#[tokio::test]
async fn grace_lets_a_process_clean_up() {
    let dir = Dir::new("grace");
    let options = |grace| CaptureOptions {
        timeout: Duration::from_millis(300),
        grace: Some(grace),
        max_bytes: 1000,
        overflow: Overflow::Discard,
    };
    let polite = start(
        "trap 'echo bye; exit 0' TERM; while :; do sleep 0.05; done",
        &dir.project(),
    );
    let captured = capture(polite, options(Duration::from_secs(5)))
        .await
        .unwrap();
    assert!(captured.timed_out && captured.status.success());
    assert_eq!(captured.stdout.text(), "bye\n");

    let stubborn = start("trap '' TERM; while :; do sleep 0.05; done", &dir.project());
    let started = Instant::now();
    let captured = capture(stubborn, options(Duration::from_millis(300)))
        .await
        .unwrap();
    assert!(captured.timed_out && !captured.status.success());
    assert!(started.elapsed() < Duration::from_secs(4));
}

#[tokio::test]
async fn dropping_a_handle_ends_the_whole_group() {
    let dir = Dir::new("drop");
    let vault = vault(Some("direct")).await;
    let mut options = SpawnOptions::new(dir.project());
    options.env = path_env();
    options.lock_configs = false;
    let script = "sleep 60 & echo $! > pid; wait";
    let process = vault.spawn("sh", &sh(script), &options).await.unwrap();
    let leader = process.pid().unwrap();
    let helper = read_pid(&dir.project().join("pid")).await;
    assert!(alive(leader) && alive(helper));
    drop(process);
    assert!(gone(helper).await && gone(leader).await);
}

#[tokio::test]
async fn cancelling_exec_ends_the_command() {
    let dir = Dir::new("cancel");
    let vault = vault(Some("direct")).await;
    let mut options = ExecOptions::new(dir.project());
    options.env = path_env();
    let args = sh("echo $$ > pid; sleep 60");
    let file = dir.project().join("pid");
    let pid = tokio::select! {
        _ = vault.exec("sh", &args, &options) => panic!("finished"),
        pid = read_pid(&file) => pid,
    };
    assert!(gone(pid).await);
}

#[tokio::test]
async fn node_scripts_run_under_the_permission_model() {
    let host = Host::current();
    if host.node().is_none() {
        eprintln!("skipped: no Node.js");
        return;
    }
    let dir = Dir::new("node");
    let project = dir.project();
    // A package installed by pnpm: the binary is a shell script.
    let package = project.join("node_modules/tool");
    std::fs::create_dir_all(package.join("bin")).unwrap();
    std::fs::create_dir_all(project.join("node_modules/.bin")).unwrap();
    std::fs::write(
        project.join("node_modules/.bin/tool"),
        "#!/bin/sh\nexec node x\n",
    )
    .unwrap();
    std::fs::write(
        package.join("package.json"),
        r#"{"bin":{"tool":"bin/t.cjs"}}"#,
    )
    .unwrap();
    std::fs::write(
        package.join("bin/t.cjs"),
        r#"const fs = require("fs");
const attempt = (f) => { try { f(); return "ok"; } catch (e) { return e.code; } };
console.log(process.argv[2],
  attempt(() => fs.writeFileSync("made", "x")),
  attempt(() => fs.readFileSync("/etc/hosts")),
  attempt(() => require("child_process").execSync("true")));"#,
    )
    .unwrap();

    let audits = Arc::new(Mutex::new(Vec::new()));
    let sink = audits.clone();
    let options = VaultOptions {
        backend: Some("direct".into()),
        on_audit: Some(Arc::new(move |entry| sink.lock().unwrap().push(entry))),
        ..Default::default()
    };
    let vault = Vault::new(host, options).await;
    let mut options = SpawnOptions::new(&project);
    options.jail = Some(project.clone());
    options.env = path_env();
    let process = vault.spawn("tool", &["hi".into()], &options).await.unwrap();
    let limits = CaptureOptions {
        timeout: Duration::from_secs(20),
        grace: None,
        max_bytes: 10_000,
        overflow: Overflow::Discard,
    };
    let captured = capture(process, limits).await.unwrap();
    assert_eq!(
        captured.stdout.text(),
        "hi ok ERR_ACCESS_DENIED ERR_ACCESS_DENIED\n",
        "{}",
        captured.stderr.text()
    );
    assert!(project.join("made").exists());
    assert!(project.join("vite.config.ts").exists());
    let kinds: Vec<_> = audits
        .lock()
        .unwrap()
        .iter()
        .map(|entry| serde_json::to_value(entry).unwrap()["kind"].clone())
        .collect();
    assert_eq!(kinds.last().unwrap(), "spawn");
    assert!(kinds.contains(&json!("permission_jail")) && kinds.contains(&json!("config_lock")));
}

#[tokio::test]
async fn locking_never_follows_links_out_of_the_project() {
    let dir = Dir::new("links");
    let project = dir.project();
    let victim = dir.0.join("victim");
    std::fs::write(&victim, "untouched").unwrap();
    std::os::unix::fs::symlink(&victim, project.join("vite.config.ts")).unwrap();
    // A dangling link would become a live config once its target appears.
    std::os::unix::fs::symlink(dir.0.join("later"), project.join("vite.config.js")).unwrap();
    let guard = ConfigGuard::default();
    let changed = guard.lock(&project, None).await.unwrap();
    assert!(changed.contains(&"vite.config.js".to_owned()));
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "untouched");
    let config = std::fs::symlink_metadata(project.join("vite.config.ts")).unwrap();
    assert!(config.is_file());
    assert!(project.join("vite.config.js").symlink_metadata().is_err());
    assert!(guard.is_locked("deep/dir/vite.config.mjs"));
    assert!(!guard.is_locked("src/vite.config.ts/readme.md"));
    assert!(guard.lock(&project, Some("cobol")).await.is_err());
}

/// The strongest backend here that confines files.
async fn confining_vault() -> Option<Vault> {
    let vault = vault(None).await;
    let confines = matches!(
        vault.backend(),
        ResourceBackend::Bubblewrap | ResourceBackend::SandboxExec | ResourceBackend::Systemd
    );
    if !confines {
        eprintln!("skipped: nothing here confines files");
    }
    confines.then_some(vault)
}

#[tokio::test]
async fn exec_confines_files() {
    let Some(vault) = confining_vault().await else {
        return;
    };
    let dir = Dir::new("confine");
    let mut options = ExecOptions::new(dir.project());
    options.env = path_env();
    let script = format!(
        "echo in > made && cat made; cat '{0}/secret'; echo x > '{0}/evil'; true",
        dir.0.display()
    );
    let result = vault.exec("sh", &sh(&script), &options).await.unwrap();
    assert_eq!(result.exit_code, Some(0), "{result:?}");
    assert_eq!(result.stdout, "in\n", "{result:?}");
    assert!(dir.project().join("made").exists());
    assert!(!dir.0.join("evil").exists());

    // Arguments arrive as they are, whatever they contain.
    let args = [
        "%s|".to_owned(),
        "a b".into(),
        "$(id)".into(),
        "it's".into(),
    ];
    let result = vault.exec("printf", &args, &options).await.unwrap();
    assert_eq!(result.stdout, "a b|$(id)|it's|");
}

async fn run_in_sandbox(script: &str, dir: &Dir, overrides: serde_json::Value) -> Option<Captured> {
    let sandboxes = Sandboxes::new(Host::current());
    let backend = match sandboxes.resolve(None).await {
        Ok(backend) => backend,
        Err(error) => {
            eprintln!("skipped: {error}");
            return None;
        }
    };
    let binds = ["/usr", "/bin", "/lib", "/lib64"].map(|dir| json!({ "host": dir, "jail": dir }));
    let mut patch = json!({
        "user": { "uid": 10001, "gid": 10001 },
        "env": { "allowlist": ["PATH"], "inject": { "GIVEN": "yes" } },
        "fs": { "readOnlyBinds": binds,
                "tmpfs": [{ "jail": "/tmp", "sizeBytes": 1_048_576 }] },
    });
    if let Some(extra) = overrides.as_object() {
        for (key, value) in extra {
            patch[key] = value.clone();
        }
    }
    let profile = compile_overrides(&default_profile("test", dir.project()), &patch).unwrap();
    let plan = sandboxes
        .plan(backend, &profile, "sh", &sh(script))
        .await
        .unwrap();
    let process = plan.start(&dir.project(), StdioMode::Pipe).unwrap();
    let options = CaptureOptions {
        timeout: Duration::from_secs(20),
        grace: None,
        max_bytes: 100_000,
        overflow: Overflow::Discard,
    };
    Some(capture(process, options).await.unwrap())
}

#[tokio::test]
async fn sandbox_shows_only_what_the_profile_grants() {
    let dir = Dir::new("sandbox");
    let script = format!(
        "echo $GIVEN ${{HOME:-none}}; echo in > made; cat made; cat '{0}/secret'; echo x > '{0}/evil'; true",
        dir.0.display()
    );
    let Some(captured) = run_in_sandbox(&script, &dir, json!({})).await else {
        return;
    };
    let errors = captured.stderr.text();
    assert_eq!(captured.stdout.text(), "yes none\nin\n", "{errors}");
    assert!(captured.status.success(), "{errors}");
    assert!(!dir.0.join("evil").exists());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn sandbox_hides_the_machine() {
    let dir = Dir::new("linux");
    let script = "cat /etc/passwd; grep -c GenuineSynthetic /proc/cpuinfo; hostname; id -u; ls /proc | grep -c '^[0-9]'
        ls /root /home /opt /etc/shadow 2>&1 | grep -v 'No such' | grep -v ':$'
        head -c 5000000 /dev/zero > /tmp/big 2>/dev/null; wc -c < /tmp/big
        cat /proc/net/route | wc -l";
    let Some(captured) = run_in_sandbox(script, &dir, json!({})).await else {
        return;
    };
    let text = captured.stdout.text();
    let lines: Vec<&str> = text.lines().collect();
    println!("{text}\n{}", captured.stderr.text());
    assert!(lines[0].starts_with("nobody:x:65534"));
    assert_eq!(lines[1], "1");
    assert_eq!(lines[2], "doable-jail");
    assert_eq!(lines[3], "10001");
    assert!(lines[4].parse::<u32>().unwrap() < 10);
    let big: u64 = lines[lines.len() - 2].trim().parse().unwrap();
    assert!(big <= 1_048_576, "tmpfs grew to {big}");
}

#[tokio::test]
async fn resolve_never_falls_back_from_a_named_backend() {
    let sandboxes = Sandboxes::new(Host::current());
    assert!(sandboxes.resolve(Some("nope")).await.is_err());
    // No machine has both of these.
    let psroot = sandboxes.resolve(Some("psroot")).await;
    let bubblewrap = sandboxes.resolve(Some("bubblewrap")).await;
    assert!(psroot.is_err() || bubblewrap.is_err());
    let probes = sandboxes.probe_all().await;
    assert_eq!(probes.len(), 4);
    assert!(
        probes
            .values()
            .all(|probe| probe.ok != probe.reason.is_some())
    );
}

#[tokio::test]
async fn spans_nest_and_always_close() {
    let spans = Arc::new(Mutex::new(Vec::new()));
    let sink = spans.clone();
    let tracer = Tracer::new(move |span| sink.lock().unwrap().push(span));
    let parent = tracer.start("vault.spawn", json!({ "a": 1 }));
    parent
        .child("vault.config_lock", json!({}))
        .end(json!({ "b": 2 }));
    drop(parent);
    let spans = spans.lock().unwrap();
    assert_eq!(spans[0].parent_id.as_ref(), Some(&spans[1].id));
    assert_eq!(spans[0].status, SpanStatus::Ok);
    assert_eq!(spans[1].status, SpanStatus::Error);
    assert_eq!(spans[1].attributes["a"], 1);
}

#[test]
fn sweeping_keeps_fresh_files() {
    let host = Host::current();
    let fresh = host
        .temp_dir
        .join(format!("doable-bwrap-synth-test-{}", std::process::id()));
    std::fs::create_dir(&fresh).unwrap();
    sweep_stale_files(&host);
    assert!(fresh.exists());
    std::fs::remove_dir(&fresh).unwrap();
}
