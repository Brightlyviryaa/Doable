//! Transient cgroup scopes. The kernel enforces the limits, so they cost nothing
//! at run time and cannot be escaped by forking.

use super::Request;
use crate::{Host, types::WrappedCommand};

/// Creates a throwaway scope. A service account without a polkit session has the
/// binary but may not create scopes, and some versions still exit with 0 then.
pub async fn works(host: &Host) -> bool {
    if host.which("systemd-run").is_none() {
        return false;
    }
    let probe = host
        .probe(
            "systemd-run",
            &[
                "--scope",
                "--quiet",
                "--property=Description=dovault-probe",
                "--",
                "true",
            ],
        )
        .await;
    probe.is_some_and(|output| {
        let stderr = output.stderr.to_lowercase();
        output.success
            && !stderr.contains("interactive authentication required")
            && !stderr.contains("failed to start transient scope unit")
    })
}

pub fn wrap(request: &Request) -> WrappedCommand {
    let limits = request.limits;
    let mut properties = Vec::new();
    if !limits.memory_max.is_empty() {
        properties.push(format!("MemoryMax={}", limits.memory_max));
    }
    if !limits.cpu_quota.is_empty() {
        properties.push(format!("CPUQuota={}", limits.cpu_quota));
    }
    if limits.tasks_max > 0 {
        properties.push(format!("TasksMax={}", limits.tasks_max));
    }
    if let Some(jail) = request.jail {
        properties.extend([
            "ProtectSystem=strict".to_owned(),
            "ProtectHome=true".to_owned(),
            format!("ReadWritePaths={}", jail.display()),
            "PrivateTmp=true".to_owned(),
            "NoNewPrivileges=true".to_owned(),
        ]);
    }
    if request.block_network {
        properties.push("IPAddressDeny=any".into());
        properties.push("IPAddressAllow=localhost".into());
    }
    let mut prefix = vec!["--scope".to_owned(), "--quiet".to_owned()];
    for property in properties {
        prefix.push("-p".into());
        prefix.push(property);
    }
    prefix.push("--".into());
    let mut wrapped = request.behind("systemd-run", prefix);
    wrapped.env = request.proxy_env();
    wrapped
}
