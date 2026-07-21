//! Namespaces without privileges, for Linux hosts without cgroup delegation.
//!
//! Memory is not limited here. `RLIMIT_AS` is no substitute: V8 reserves far
//! more address space than it uses and dies under any sensible value.

use std::path::Path;

use super::Request;
use crate::{Host, types::WrappedCommand};

/// Bound when present: distributions differ in which of these exist.
const SYSTEM_DIRS: [&str; 7] = ["/usr", "/bin", "/sbin", "/lib", "/lib64", "/lib32", "/etc"];

/// Enters the same namespaces a jailed command gets. Containers and hardened
/// kernels often have `bwrap` installed but forbid user namespaces.
pub async fn works(host: &Host) -> bool {
    if host.which("bwrap").is_none() {
        return false;
    }
    let mut args = namespaces();
    args.push("true".into());
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    host.probe("bwrap", &args)
        .await
        .is_some_and(|output| output.success)
}

fn namespaces() -> Vec<String> {
    let mut args = Vec::new();
    for dir in SYSTEM_DIRS
        .into_iter()
        .filter(|dir| Path::new(dir).exists())
    {
        args.extend(["--ro-bind", dir, dir]);
    }
    args.extend([
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--tmpfs",
        "/tmp",
        "--unshare-user",
        "--unshare-pid",
        "--unshare-uts",
        "--unshare-ipc",
        "--die-with-parent",
        "--new-session",
    ]);
    args.into_iter().map(str::to_owned).collect()
}

pub fn wrap(request: &Request) -> WrappedCommand {
    // A cap on processes stops fork bombs in both modes.
    let limit = [
        format!("--nproc={}", request.limits.tasks_max),
        "--".to_owned(),
    ];
    let Some(jail) = request.jail else {
        let mut wrapped = request.behind("prlimit", limit.into());
        wrapped.env = request.proxy_env();
        return wrapped;
    };
    let jail = jail.to_string_lossy();
    let mut prefix = namespaces();
    if request.block_network {
        prefix.push("--unshare-net".into());
    }
    prefix.extend(["--bind", &jail, &jail, "--chdir", &jail, "prlimit"].map(str::to_owned));
    prefix.extend(limit);
    request.behind("bwrap", prefix)
}
