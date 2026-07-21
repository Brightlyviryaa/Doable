//! Windows: psroot (AppContainer), job objects, and a V8 heap limit.

use std::{io, path::PathBuf};

use super::Request;
use crate::{Host, types::WrappedCommand};

/// Creates a job object, joins it and runs the command inside it.
const JOB_WRAPPER: &str = include_str!("../../assets/job-wrapper.ps1");

pub fn psroot(host: &Host) -> Option<PathBuf> {
    host.var("DOABLE_PSROOT_PATH")
        .map(PathBuf::from)
        .filter(|path| path.exists())
        .or_else(|| {
            std::env::current_dir()
                .ok()?
                .ancestors()
                .map(|dir| dir.join("vendor/psroot/psroot.exe"))
                .find(|path| path.exists())
        })
        .or_else(|| host.which("psroot"))
}

pub fn wrap_psroot(request: &Request) -> WrappedCommand {
    let limits = request.limits;
    let mut prefix = vec![
        "spawn".to_owned(),
        "--memory".to_owned(),
        limits.memory_max.clone(),
        "--cpu-rate".to_owned(),
        limits.cpu_percent().to_string(),
        "--max-procs".to_owned(),
        limits.tasks_max.to_string(),
        "--network".to_owned(),
        if request.block_network {
            "none"
        } else {
            "outbound"
        }
        .to_owned(),
    ];
    if let Some(jail) = request.jail {
        let jail = jail.to_string_lossy();
        prefix.extend(["--rw", &jail, "--workdir", &jail].map(str::to_owned));
    }
    prefix.push("--".into());
    let program = psroot(request.host).unwrap_or_else(|| "psroot.exe".into());
    request.behind(&program.to_string_lossy(), prefix)
}

pub fn wrap_heap(request: &Request) -> WrappedCommand {
    let mut wrapped = request.unchanged();
    wrapped
        .env
        .insert("NODE_OPTIONS".into(), heap_limit(request));
    wrapped
}

fn heap_limit(request: &Request) -> String {
    let inherited = request.host.var("NODE_OPTIONS").unwrap_or_default();
    format!(
        "{inherited} --max-old-space-size={}",
        request.limits.memory_mb()
    )
    .trim()
    .to_owned()
}

/// Job objects limit resources; Windows cannot confine files this way, so a jail
/// changes nothing here.
pub fn wrap(request: &Request) -> io::Result<WrappedCommand> {
    let script = write_job_wrapper(request.host)?;
    let limits = request.limits;
    let mut env = request.proxy_env();
    env.extend(
        [
            ("NODE_OPTIONS", heap_limit(request)),
            // Through the environment, because PowerShell mangles quoted arguments.
            ("__DOVAULT_EXE", request.command.to_owned()),
            (
                "__DOVAULT_ARGS",
                serde_json::Value::from(request.args).to_string(),
            ),
            (
                "__DOVAULT_MEM",
                (limits.memory_mb() * 1024 * 1024).to_string(),
            ),
            ("__DOVAULT_CPU", (limits.cpu_percent() * 100).to_string()),
            ("__DOVAULT_TASKS", limits.tasks_max.to_string()),
        ]
        .map(|(key, value)| (key.to_owned(), value)),
    );
    let args = [
        "-NoProfile",
        "-NoLogo",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
    ];
    Ok(WrappedCommand {
        command: "powershell.exe".into(),
        args: args
            .into_iter()
            .map(str::to_owned)
            .chain([script.to_string_lossy().into_owned()])
            .collect(),
        env,
    })
}

fn write_job_wrapper(host: &Host) -> io::Result<PathBuf> {
    let dir = host.temp_dir.join("dovault");
    std::fs::create_dir_all(&dir)?;
    let script = dir.join("job-wrapper.ps1");
    // Checked every time: another program may have changed the shared file.
    if std::fs::read_to_string(&script).ok().as_deref() != Some(JOB_WRAPPER) {
        std::fs::write(&script, JOB_WRAPPER)?;
    }
    Ok(script)
}
