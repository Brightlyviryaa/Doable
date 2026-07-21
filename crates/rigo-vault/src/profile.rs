//! A declarative description of the world a sandboxed process sees. Backends
//! translate it; nothing here touches the machine.

use std::{collections::BTreeMap, path::PathBuf};

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::VaultError;

/// `nobody`, for processes without a user of their own.
const NOBODY: u32 = 65534;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScopeAction {
    Allow,
    Deny,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NetworkMode {
    None,
    Loopback,
    /// Shares the host network; rules per sandbox user limit what gets out.
    EgressAllowlist,
    Host,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SeccompAction {
    Errno,
    Kill,
    Trap,
    Log,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CpuInfo {
    pub cores: u32,
    pub model_name: String,
    pub mhz: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemInfo {
    pub total_kb: u64,
    pub available_kb: u64,
}

/// Made-up `/proc` content, so the host's hardware stays private and runtimes
/// size themselves for the sandbox.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcOverlay {
    pub cpuinfo: CpuInfo,
    pub meminfo: MemInfo,
    pub uptime_sec: f64,
    pub loadavg: [f64; 3],
    /// Files to replace with nothing.
    pub mask: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bind {
    pub host: PathBuf,
    pub jail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tmpfs {
    pub jail: String,
    pub size_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Filesystem {
    /// The project, writable at `/work`.
    pub root_dir: PathBuf,
    pub read_only_binds: Vec<Bind>,
    pub tmpfs: Vec<Tmpfs>,
    pub proc_overlay: ProcOverlay,
    /// Files in `/etc` and their content.
    pub etc_synth: IndexMap<String, String>,
    /// Paths that must not be visible.
    pub masks: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Namespaces {
    pub pid: bool,
    pub net: NetworkMode,
    pub uts: bool,
    pub ipc: bool,
    pub user: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct User {
    pub uid: u32,
    pub gid: u32,
    /// `/etc/passwd` line per visible uid.
    pub passwd: BTreeMap<u32, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Syscalls {
    pub caps_keep: Vec<String>,
    pub seccomp_default: SeccompAction,
    pub seccomp_deny: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seccomp_allow: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Limits {
    pub mem_bytes: u64,
    pub cpu_quota_percent: u32,
    pub nproc: u32,
    pub nofile: u32,
    /// 0 for no limit.
    pub cpu_time_seconds: f64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkRules {
    pub default_action: ScopeAction,
    pub allow: Vec<String>,
    pub deny: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvPolicy {
    /// Copied from our own environment.
    pub allowlist: Vec<String>,
    /// Wins over the allowlist.
    pub inject: IndexMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxProfile {
    /// `"ai-bash"`, `"vite-preview"`, `"build"`, ...
    pub id: String,
    pub fs: Filesystem,
    pub ns: Namespaces,
    pub user: User,
    pub syscalls: Syscalls,
    pub limits: Limits,
    pub network: NetworkRules,
    pub env: EnvPolicy,
    /// Enforced by whoever runs the process. 0 for no limit.
    pub timeout_ms: u64,
}

impl SandboxProfile {
    pub fn from_json(value: Value) -> Result<Self, VaultError> {
        let profile: Self = serde_json::from_value(value)
            .map_err(|error| VaultError::InvalidProfile(error.to_string()))?;
        let paths = &profile.fs;
        let missing = if profile.id.is_empty() {
            "id"
        } else if paths.root_dir.as_os_str().is_empty() {
            "fs.rootDir"
        } else if paths
            .read_only_binds
            .iter()
            .any(|bind| bind.jail.is_empty() || bind.host.as_os_str().is_empty())
        {
            "fs.readOnlyBinds"
        } else if paths.tmpfs.iter().any(|mount| mount.jail.is_empty()) {
            "fs.tmpfs"
        } else {
            return Ok(profile);
        };
        Err(VaultError::InvalidProfile(format!("{missing} is empty")))
    }
}

/// A strict baseline: no network, one core's worth of `/proc`, 256 MB, one
/// minute.
pub fn default_profile(id: &str, project_root: impl Into<PathBuf>) -> SandboxProfile {
    let nobody = format!("nobody:x:{NOBODY}:{NOBODY}:nobody:/work:/usr/sbin/nologin");
    let owned = |items: &[&str]| items.iter().map(|item| (*item).to_owned()).collect();
    SandboxProfile {
        id: id.into(),
        fs: Filesystem {
            root_dir: project_root.into(),
            read_only_binds: Vec::new(),
            tmpfs: Vec::new(),
            proc_overlay: ProcOverlay {
                cpuinfo: CpuInfo {
                    cores: 1,
                    model_name: "synthetic".into(),
                    mhz: 1000.0,
                },
                meminfo: MemInfo {
                    total_kb: 262_144,
                    available_kb: 262_144,
                },
                uptime_sec: 0.0,
                loadavg: [0.0; 3],
                mask: owned(&["/proc/cpuinfo"]),
            },
            etc_synth: [("/etc/passwd".to_owned(), format!("{nobody}\n"))].into(),
            masks: owned(&["/proc/cpuinfo", "/etc/passwd", "/etc/shadow", "/opt"]),
        },
        ns: Namespaces {
            pid: true,
            net: NetworkMode::None,
            uts: true,
            ipc: true,
            user: true,
        },
        user: User {
            uid: NOBODY,
            gid: NOBODY,
            passwd: [(NOBODY, nobody)].into(),
        },
        syscalls: Syscalls {
            caps_keep: Vec::new(),
            seccomp_default: SeccompAction::Errno,
            seccomp_deny: Vec::new(),
            seccomp_allow: Some(Vec::new()),
        },
        limits: Limits {
            mem_bytes: 256 * 1024 * 1024,
            cpu_quota_percent: 25,
            nproc: 32,
            nofile: 1024,
            cpu_time_seconds: 60.0,
        },
        network: NetworkRules {
            default_action: ScopeAction::Deny,
            allow: Vec::new(),
            deny: Vec::new(),
        },
        env: EnvPolicy {
            allowlist: Vec::new(),
            inject: IndexMap::new(),
        },
        timeout_ms: 60_000,
    }
}

/// Merges a partial profile over a base. Objects merge key by key; lists and
/// scalars are replaced whole, so `deny: []` really empties the list.
pub fn compile_overrides(
    base: &SandboxProfile,
    overrides: &Value,
) -> Result<SandboxProfile, VaultError> {
    let mut merged = serde_json::to_value(base)
        .map_err(|error| VaultError::InvalidProfile(error.to_string()))?;
    merge(&mut merged, overrides);
    SandboxProfile::from_json(merged)
}

fn merge(base: &mut Value, patch: &Value) {
    match (base, patch) {
        (Value::Object(base), Value::Object(patch)) => {
            for (key, value) in patch {
                merge(base.entry(key).or_insert(Value::Null), value);
            }
        }
        (base, patch) => *base = patch.clone(),
    }
}
