//! Turns the source of a project into what visitors get.

use std::{path::{Path, PathBuf}, sync::Arc, time::{Duration, SystemTime}};

use indexmap::IndexMap;
use serde_json::Value;
use tokio::{fs, task::JoinSet, time::timeout};

use super::{Kind, Log, Project, Publish, Refused};
use crate::{
    Shared,
    limits::{BUILD_TIMEOUT, NEEDS_TIMEOUT},
    preview::{events::{self, Filter, without_colors}, owners::Part, packages, program::Program, setup, variables},
};

/// Its later versions make something that only runs at Cloudflare.
const TANSTACK_SETTINGS: &str = "@lovable.dev/vite-tanstack-config";
const TANSTACK_VERSION: &str = "2.4.0";

/// Whether the project is one of TanStack Start, which needs a server.
pub async fn is_tanstack(folder: &Path) -> bool {
    let package = packages::read(folder).await.unwrap_or_default();
    let there = |names: &[&str]| names.iter().any(|name| folder.join(name).is_file());
    ["@tanstack/react-start", TANSTACK_SETTINGS].iter().any(|name| packages::wanted(&package, name).is_some())
        || (there(&["src/start.tsx", "src/start.ts"]) && there(&["routeTree.gen.ts", "src/routeTree.gen.ts"]))
}

/// Has the project use a version whose output can be served here.
async fn pin(folder: &Path, log: &Log) -> Result<(), String> {
    let Some(mut package) = packages::read(folder).await else { return Ok(()) };
    let mut old = None;
    for kind in ["dependencies", "devDependencies"] {
        let field = package.get_mut(kind).and_then(|list| list.get_mut(TANSTACK_SETTINGS));
        if let Some(version) = field.filter(|version| **version != *TANSTACK_VERSION) {
            old = Some(std::mem::replace(version, Value::from(TANSTACK_VERSION)));
        }
    }
    let Some(old) = old else { return Ok(()) };
    packages::write(folder, &package).await?;
    let _ = fs::remove_dir_all(folder.join("node_modules").join(TANSTACK_SETTINGS)).await;
    log.say(&format!("{TANSTACK_SETTINGS} is now {TANSTACK_VERSION} instead of {old}, which can be published here"));
    packages::add(folder, &[], NEEDS_TIMEOUT).await
}

/// What is there before the build, none of it from the last time.
async fn prepare(project: &Project, log: &Log) -> Result<(), String> {
    let folder = &*project.folder;
    if project.kind == Kind::Tanstack {
        pin(folder, log).await?;
    }
    let tool = project.kind.tool();
    if !folder.join("node_modules").join(tool).join("package.json").exists() {
        log.say(&format!("Installing dependencies ({tool} is missing)..."));
        packages::add(folder, &[], NEEDS_TIMEOUT).await?;
    }
    setup::link(folder).await?;
    if project.kind == Kind::Next {
        setup::next(folder)?;
    } else {
        setup::plugin(folder)?;
    }
    for name in ["dist", "out", ".next/standalone", ".next/static", ".next/server"] {
        let _ = fs::remove_dir_all(folder.join(name)).await;
    }
    // Written by older versions. The variables of now are in the environment.
    let _ = fs::remove_file(folder.join(".env.production.local")).await;
    Ok(())
}

/// What a build made.
pub enum Made {
    /// Files that are sent as they are.
    Files(PathBuf),
    Server,
}

/// What there is after a build.
fn find(project: &Project, since: SystemTime) -> Result<Made, String> {
    let at = |name: &str| project.folder.join(name);
    let filled = |path: &Path| path.read_dir().is_ok_and(|mut files| files.next().is_some());
    match project.kind {
        Kind::Vite if at("dist").join("index.html").is_file() => Ok(Made::Files(at("dist"))),
        Kind::Vite if filled(&at("dist")) => Err("The build made no index.html, so there is no page to show.".into()),
        Kind::Vite => Err("The build made no files in \"dist\". Check \"build.outDir\" in the settings of Vite.".into()),
        Kind::Tanstack if at("dist/server/server.js").is_file() => Ok(Made::Server),
        Kind::Tanstack => Err("The build made no \"dist/server/server.js\" to start a server with.".into()),
        Kind::Next if at(".next/standalone/server.js").is_file() => Ok(Made::Server),
        Kind::Next => {
            // The clocks of files can be a little behind.
            let new = at("out").metadata().and_then(|found| found.modified());
            if new.is_ok_and(|time| time + Duration::from_secs(2) >= since) && filled(&at("out")) {
                return Ok(Made::Files(at("out")));
            }
            Err("The build made no server. Set output: \"standalone\" in next.config.".into())
        }
    }
}

fn command(project: &Project, base: &str, mut env: IndexMap<String, String>) -> (Vec<String>, IndexMap<String, String>) {
    let start = |path: &str| project.folder.join("node_modules").join(path).to_string_lossy().into_owned();
    let own = env.get("NODE_OPTIONS").cloned().unwrap_or_default();
    let mut set = |name: &str, value: &str| env.insert(name.into(), value.into());
    set("NODE_ENV", "production");
    set("NODE_OPTIONS", format!("--max-old-space-size=4096 {own}").trim());
    set("FORCE_COLOR", "0");
    if project.kind == Kind::Next {
        set("NEXT_TELEMETRY_DISABLED", "1");
        if base != "/" {
            set("DOABLE_BASE_PATH", base);
        }
        return (vec![start("next/dist/bin/next"), "build".into()], env);
    }
    if project.kind == Kind::Tanstack {
        set("NITRO_PRESET", "node-server");
        set("NITRO_OUTPUT_DIR", ".output");
    }
    let mut args = vec![start("vite/bin/vite.js"), "build".into(), "--outDir".into(), "dist".into()];
    if base != "/" {
        args.extend(["--base".into(), base.into()]);
    }
    (args, env)
}

/// Builds a project whose files can be reached under `base`. Its files are those
/// of this program afterwards.
pub async fn build(app: &Shared, publish: &Publish, project: &Project, base: &str, log: &Arc<Log>) -> Result<Made, Refused> {
    let owners = &app.previews.owners;
    let start = SystemTime::now();
    if project.kind == Kind::Next {
        // It writes to the same folder.
        app.previews.stop(publish.project).await;
    }
    owners.take_back(&project.folder).await;
    let install = |why: String| Refused::new("build_failed_install", format!("Dependency install failed: {why}"));
    prepare(project, log).await.map_err(install)?;

    let target = if publish.preview { "preview" } else { "production" };
    let next = project.kind == Kind::Next;
    let env = variables::read(app, &project.workspace, publish.project, Some(publish.user), target, next).await?;
    let filter = Filter::read(app, &project.workspace, &project.folder.to_string_lossy(), env.values().cloned()).await;
    let filter = Arc::new(filter);
    let (args, env) = command(project, base, env);

    let mut owner = owners.of(publish.project, &project.folder, Part::Build).await;
    if let Some(uid) = owner
        && let Err(error) = owners.give(&project.folder, uid).await
    {
        tracing::error!("project {} has no user of its own for its build: {error}", publish.project);
        owners.release(publish.project, Part::Build);
        owner = None;
    }
    let folder = &*project.folder;
    let program = Program { part: Part::Build, project: publish.project, folder, workspace: &project.workspace, owner, args, env };
    let result = async {
        let mut process = program.start(app).await?;
        let mut readers = JoinSet::new();
        let heard = || {
            let (log, filter) = (Arc::clone(log), Arc::clone(&filter));
            move |line: &str| {
                if let Some(line) = filter.apply(&without_colors(line)) {
                    log.say(&line);
                }
            }
        };
        let place = || (Arc::clone(app), publish.project);
        if let Some(out) = process.take_stdout() {
            readers.spawn(events::read(out, "stdout", place(), Arc::clone(&filter), heard()));
        }
        if let Some(error) = process.take_stderr() {
            readers.spawn(events::read(error, "stderr", place(), Arc::clone(&filter), heard()));
        }
        let ended = timeout(BUILD_TIMEOUT, process.wait()).await;
        owners.end(process, publish.project).await;
        let _ = timeout(Duration::from_secs(1), async { while readers.join_next().await.is_some() {} }).await;
        match ended {
            Err(_) => Err(format!("Build timed out after {}s", BUILD_TIMEOUT.as_secs())),
            Ok(Err(error)) => Err(error.to_string()),
            Ok(Ok(status)) if status.success() => Ok(()),
            Ok(Ok(status)) => {
                let code = status.code().map_or_else(|| "null".into(), |code| code.to_string());
                Err(format!("Build exited with code {code}"))
            }
        }
    };
    let result = result.await;
    owners.release(publish.project, Part::Build);
    owners.take_back(&project.folder).await;
    let made = result.and_then(|()| find(project, start)).map_err(|why| Refused::new("build_failed_compile", why))?;
    log.say(&format!("\nBuild completed successfully in {:.1}s", start.elapsed().unwrap_or_default().as_secs_f64()));
    Ok(made)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn what_was_made() {
        let place = tempfile::tempdir().unwrap();
        let put = |name: &str, text: &str| crate::files::write(place.path(), name, text).unwrap();
        let project = |kind| Project { kind, ..Project::test(place.path()) };
        let found = |kind| find(&project(kind), SystemTime::now());
        put("package.json", "{}");
        assert!(!is_tanstack(place.path()).await);
        put("package.json", r#"{"devDependencies":{"@lovable.dev/vite-tanstack-config":"^2"}}"#);
        assert!(is_tanstack(place.path()).await);
        for kind in [Kind::Vite, Kind::Next, Kind::Tanstack] {
            assert!(found(kind).is_err());
        }
        put("dist/a.js", "");
        assert!(found(Kind::Vite).err().unwrap().contains("index.html"));
        put("dist/index.html", "");
        assert!(matches!(found(Kind::Vite), Ok(Made::Files(_))));
        put("out/index.html", "");
        assert!(matches!(found(Kind::Next), Ok(Made::Files(_))));
        // It is from another build.
        assert!(find(&project(Kind::Next), SystemTime::now() + Duration::from_secs(60)).is_err());
        put(".next/standalone/server.js", "");
        assert!(matches!(found(Kind::Next), Ok(Made::Server)));

        let (args, env) = command(&project(Kind::Vite), "/sites/a/", IndexMap::from([("NODE_OPTIONS".into(), "--a".into())]));
        assert_eq!(args[1..], ["build", "--outDir", "dist", "--base", "/sites/a/"]);
        assert_eq!((&*env["NODE_ENV"], &*env["NODE_OPTIONS"]), ("production", "--max-old-space-size=4096 --a"));
    }
}
