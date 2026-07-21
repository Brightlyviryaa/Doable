//! Compares this crate with what the TypeScript package produced. See
//! `generate-expected.mjs`. Deliberate differences are undone in `as_original`.

use std::{collections::BTreeMap, path::Path};

use indexmap::IndexMap;
use rigo_vault::{
    ConfigGuard, Host, ResourceBackend, ResourceLimits, compile_overrides, default_profile,
    node_jail::{self, NodeJailOptions},
    sandbox::{SandboxBackend, Sandboxes},
};
use serde_json::{Value, json};

fn expected() -> Value {
    serde_json::from_str(include_str!("expected.json")).unwrap()
}

fn host() -> Host {
    Host::current()
        .with_env("PATH", Some("/usr/bin:/bin"))
        .with_env("LANG", Some("C.UTF-8"))
        .with_env("NODE_OPTIONS", Some("--trace-warnings"))
        .with_env("DOABLE_PSROOT_PATH", None)
        .with_env("MISSING", None)
}

/// JavaScript has one number type; make 1000 and 1000.0 compare equal.
fn floats(value: &mut Value) {
    match value {
        Value::Number(number) => *value = json!(number.as_f64()),
        Value::Array(items) => items.iter_mut().for_each(floats),
        Value::Object(map) => map.values_mut().for_each(floats),
        _ => {}
    }
}

fn same(actual: impl serde::Serialize, expected: &Value, what: &str) {
    let mut actual = serde_json::to_value(actual).unwrap();
    let mut expected = expected.clone();
    floats(&mut actual);
    floats(&mut expected);
    assert_eq!(actual, expected, "{what}");
}

fn strings(value: &Value) -> Vec<String> {
    serde_json::from_value(value.clone()).unwrap()
}

#[test]
fn resource_backends_wrap_alike() {
    let backends = [
        ResourceBackend::Systemd,
        ResourceBackend::Bubblewrap,
        ResourceBackend::AppleContainer,
        ResourceBackend::Gvisor,
        ResourceBackend::Psroot,
        ResourceBackend::WindowsHeap,
        ResourceBackend::Windows,
        ResourceBackend::Direct,
    ];
    let args = ["--port", "3100", "a b", "it's", ""].map(str::to_owned);
    let expected = expected();
    let cases = expected["wraps"].as_array().unwrap();
    assert!(cases.len() > 70);
    for case in cases {
        let backend = backends
            .into_iter()
            .find(|backend| backend.name() == case["backend"])
            .unwrap();
        let limits = ResourceLimits {
            memory_max: case["limits"]["memoryMax"].as_str().unwrap().into(),
            cpu_quota: case["limits"]["cpuQuota"].as_str().unwrap().into(),
            tasks_max: case["limits"]["tasksMax"].as_u64().unwrap() as u32,
        };
        let block = case["blockNetwork"].as_bool().unwrap();
        let mut wrapped = match case["jail"].as_str() {
            Some(jail) => {
                backend.wrap_exec(&host(), "vite", &args, &limits, block, Path::new(jail))
            }
            None => backend.wrap_spawn(&host(), "vite", &args, &limits, block),
        }
        .unwrap();
        for arg in &mut wrapped.args {
            if arg.ends_with("job-wrapper.ps1") {
                *arg = "job-wrapper.ps1".into();
            }
        }
        let what = format!("{} jail={} net={block}", backend.name(), case["jail"]);
        same(&wrapped.command, &case["command"], &what);
        same(&wrapped.args, &case["args"], &what);
        same(&wrapped.env, &case["env"], &what);
    }
}

#[test]
fn profiles_merge_alike() {
    let expected = expected();
    let base = default_profile("ai-bash", "/projects/0b1c");
    same(&base, &expected["base"], "default profile");
    for case in expected["profiles"].as_array().unwrap() {
        let merged = compile_overrides(&base, &case["override"]).unwrap();
        same(&merged, &case["result"], &case["override"].to_string());
    }
}

/// Undoes what we do differently on purpose in a `bwrap` command line.
fn as_original(argv: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut argv = argv.into_iter();
    while let Some(arg) = argv.next() {
        match arg.as_str() {
            // The original ignores tmpfs sizes and fails on missing binds.
            "--size" => drop(argv.next()),
            "--ro-bind-try" => out.push("--ro-bind".into()),
            // It also mounts directories over masked files, which bwrap refuses.
            "/dev/null" => {
                out.pop();
                out.push("--tmpfs".into());
            }
            _ => match arg.rsplit_once('/') {
                Some((dir, file)) if dir.contains("doable-bwrap-synth-") => {
                    out.push(format!("SYNTH/{}", file.replace("__proc__", "")));
                }
                _ => out.push(arg),
            },
        }
    }
    out
}

#[tokio::test]
async fn sandboxes_plan_alike() {
    let expected = expected();
    let base = default_profile("ai-bash", "/projects/0b1c");
    let sandboxes = Sandboxes::new(host());
    let args = ["-c", "echo hi"].map(str::to_owned);
    for case in expected["plans"].as_array().unwrap() {
        let backend = [
            SandboxBackend::Bubblewrap,
            SandboxBackend::Systemd,
            SandboxBackend::Psroot,
        ]
        .into_iter()
        .find(|backend| backend.id() == case["backend"])
        .unwrap();
        let index = case["profile"].as_u64().unwrap() as usize;
        let profile = compile_overrides(&base, &expected["profiles"][index]["override"]).unwrap();
        let plan = sandboxes
            .plan(backend, &profile, "sh", &args)
            .await
            .unwrap();
        let what = format!("{} profile {index}", backend.id());
        same(&plan.env, &case["env"], &what);

        let mut wanted = strings(&case["argv"]);
        if backend == SandboxBackend::Bubblewrap {
            let dir = plan
                .argv
                .iter()
                .find(|arg| arg.contains("doable-bwrap-synth-"))
                .and_then(|arg| Path::new(arg).parent())
                .unwrap()
                .to_owned();
            let files: BTreeMap<String, String> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .map(|path| {
                    let name = path.file_name().unwrap().to_str().unwrap();
                    let content = std::fs::read_to_string(&path).unwrap();
                    (name.replace("__proc__", ""), content)
                })
                .collect();
            same(&files, &case["files"], &what);
            // The original hides a synthetic /etc/passwd again.
            let hidden: Vec<_> = profile
                .fs
                .etc_synth
                .keys()
                .cloned()
                .chain(["/proc/cpuinfo".to_owned()])
                .collect();
            let mut at = 0;
            while at + 1 < wanted.len() {
                if wanted[at] == "--tmpfs" && hidden.contains(&wanted[at + 1]) {
                    wanted.drain(at..at + 2);
                } else {
                    at += 1;
                }
            }
            let actual: Vec<String> = as_original(plan.argv.clone());
            assert_eq!(actual, wanted, "{what}");
            drop(plan);
            assert!(!dir.exists(), "synthetic files outlived the plan");
        } else {
            assert_eq!(plan.argv, wanted, "{what}");
        }
    }
}

#[tokio::test]
async fn config_guard_locks_alike() {
    let expected = expected();
    let templates: IndexMap<String, String> =
        [("custom.config.js".to_owned(), "safe".to_owned())].into();
    let guard = ConfigGuard::new(&templates, &["extra.lock".to_owned()]);
    for case in expected["locks"].as_array().unwrap() {
        let dir = tempdir(&format!("guard-{}", case["framework"]));
        for file in strings(&case["before"]) {
            std::fs::write(dir.join(file), "x").unwrap();
        }
        let modified = guard.lock(&dir, case["framework"].as_str()).await.unwrap();
        let what = case["framework"].to_string();
        same(&modified, &case["modified"], &what);
        let after: BTreeMap<String, String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap())
            .map(|entry| {
                (
                    entry.file_name().into_string().unwrap(),
                    std::fs::read_to_string(entry.path()).unwrap(),
                )
            })
            .collect();
        same(&after, &case["after"], &what);
        let locked: Vec<_> = guard.locked_file_names().collect();
        same(&locked, &case["lockedFileNames"], &what);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn node_flags_are_alike() {
    let host = Host::current();
    let Some(node) = host.node() else {
        eprintln!("skipped: no Node.js");
        return;
    };
    let dir = tempdir("node-flags");
    std::fs::write(dir.join("a.js"), "").unwrap();
    let temp = host.temp_dir.to_string_lossy().into_owned();
    let bin = node.parent().unwrap().to_string_lossy().into_owned();
    for case in expected()["jailFlags"].as_array().unwrap() {
        let read_only: Vec<_> = strings(&case["readOnlyPaths"])
            .into_iter()
            .map(Into::into)
            .collect();
        let options = NodeJailOptions {
            jail: Path::new("/projects/x/../p"),
            read_only_paths: &read_only,
            allow_child_process: case["allowChildProcess"].as_bool().unwrap(),
        };
        let wrapped = node_jail::wrap(&host, "a.js", &["arg".into()], &dir, &options).unwrap();
        let (flags, rest) = wrapped.args.split_at(wrapped.args.len() - 2);
        assert_eq!(rest, [dir.join("a.js").to_str().unwrap(), "arg"]);
        let flags: Vec<String> = flags
            .iter()
            .map(|flag| flag.replace(&temp, "TMP").replace(&bin, "NODE"))
            .collect();
        same(&flags, &case["flags"], "node flags");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

fn tempdir(name: &str) -> std::path::PathBuf {
    let name: String = name.chars().filter(|c| c.is_alphanumeric()).collect();
    let dir = std::fs::canonicalize(std::env::temp_dir())
        .unwrap()
        .join(format!("rigo-vault-parity-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
