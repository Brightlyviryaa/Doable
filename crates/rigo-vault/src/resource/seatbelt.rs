//! macOS: Seatbelt profiles, and Apple's container CLI.
//!
//! macOS has no cgroups, so memory and CPU are not limited under Seatbelt.

use std::path::{Path, PathBuf};

use super::Request;
use crate::{Host, types::WrappedCommand};

pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// What programs need to start at all: the dynamic linker, system libraries and
/// installed tools. All of it is read-only.
const READABLE: [&str; 12] = [
    "/usr",
    "/bin",
    "/sbin",
    "/System",
    "/Library",
    "/opt/homebrew",
    "/opt/local",
    "/private/etc",
    "/private/var/db",
    "/private/var/select",
    "/nix/store",
    "/dev",
];

/// Network access a profile grants.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Net {
    None,
    /// Listen on and connect to this machine only.
    Local,
    Open,
}

fn network_rules(net: Net) -> &'static str {
    match net {
        Net::None => "(deny network*)",
        Net::Local => {
            "(deny network*)
(allow network-bind network-inbound (local ip \"localhost:*\"))
(allow network-outbound (remote ip \"localhost:*\"))"
        }
        Net::Open => "(allow network*)\n(allow system-socket)",
    }
}

/// A profile that denies everything except running programs, reading the system
/// and `readable`, and changing files under `writable`.
pub fn confined(readable: &[PathBuf], writable: &[PathBuf], net: Net) -> String {
    let mut reads: Vec<String> = READABLE.iter().map(|dir| subpath(Path::new(dir))).collect();
    reads.extend(readable.iter().map(|dir| subpath(dir)));
    let writes: Vec<String> = writable.iter().map(|dir| subpath(dir)).collect();
    let mut profile = format!(
        "(version 1)
(deny default)
(allow process-fork process-exec* process-info* signal)
(allow sysctl-read mach-lookup ipc-posix-shm* ipc-posix-sem* pseudo-tty)
(allow file-read-metadata)
(allow file-read* (literal \"/\") {})
(allow file-write-data file-ioctl (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/tty\"))
",
        reads.join(" ")
    );
    if !writes.is_empty() {
        profile += &format!("(allow file-read* file-write* {})\n", writes.join(" "));
    }
    profile + network_rules(net) + "\n"
}

/// Seatbelt matches real paths, and `/tmp` and `/var` are links on macOS.
fn subpath(path: &Path) -> String {
    let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.into());
    let escaped = real
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    format!("(subpath \"{escaped}\")")
}

pub fn wrap(request: &Request) -> WrappedCommand {
    let net = if request.block_network {
        Net::Local
    } else {
        Net::Open
    };
    let profile = match request.jail {
        Some(jail) => {
            let mut readable = Vec::new();
            // Version managers keep Node outside the system directories.
            readable.extend(
                request
                    .host
                    .node()
                    .and_then(|node| Some(node.parent()?.parent()?.to_owned())),
            );
            confined(&readable, &[jail.to_owned()], net)
        }
        None => format!("(version 1)\n(allow default)\n{}\n", network_rules(net)),
    };
    request.behind(SANDBOX_EXEC, vec!["-p".into(), profile])
}

pub async fn macos_15_or_newer(host: &Host) -> bool {
    // macOS 15 is Darwin 24.
    host.probe("/usr/bin/uname", &["-r"])
        .await
        .and_then(|output| output.stdout.split('.').next()?.parse::<u32>().ok())
        .is_some_and(|darwin| darwin >= 24)
}

pub fn wrap_container(request: &Request) -> WrappedCommand {
    let mut prefix = vec!["run".to_owned(), "--rm".to_owned()];
    if let Some(jail) = request.jail {
        prefix.push("-v".into());
        prefix.push(format!("{}:/work", jail.display()));
        prefix.extend(["--workdir", "/work"].map(str::to_owned));
    }
    prefix.extend([
        "--memory".to_owned(),
        request.limits.memory_max.clone(),
        "--cpu".to_owned(),
        // The CLI counts cores, not percent.
        (f64::from(request.limits.cpu_percent()) / 100.0).to_string(),
        "--".to_owned(),
    ]);
    request.behind("container", prefix)
}
