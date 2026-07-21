//! Profile-driven sandboxes.
//!
//! [`Sandboxes::resolve`] picks a backend for this host, [`Sandboxes::plan`]
//! turns a profile and a command into a [`SpawnPlan`], and [`SpawnPlan::start`]
//! runs it.

mod bubblewrap;
mod layers;
mod plan;

use std::{
    path::Path,
    time::{Duration, Instant},
};

use indexmap::IndexMap;
use serde::Serialize;
use tokio::sync::{Mutex, OnceCell};

pub use layers::{DeclaredLayers, FsIsolation, Layers};
pub use plan::{SpawnPlan, SynthDir, sweep_stale_files};

use crate::{
    Host, Os,
    profile::{NetworkMode, SandboxProfile},
    resource::{psroot, seatbelt},
    types::VaultError,
};

/// How long to believe that a backend does not work.
const RETRY_UNAVAILABLE: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SandboxBackend {
    Psroot,
    Bubblewrap,
    SandboxExec,
    Systemd,
}

/// Best first.
const ALL: [SandboxBackend; 4] = [
    SandboxBackend::Psroot,
    SandboxBackend::Bubblewrap,
    SandboxBackend::SandboxExec,
    SandboxBackend::Systemd,
];

/// Whether a backend can run here, for diagnostics.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Availability {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl Availability {
    fn no(reason: impl Into<String>) -> Self {
        Self {
            ok: false,
            reason: Some(reason.into()),
        }
    }

    const YES: Self = Self {
        ok: true,
        reason: None,
    };
}

impl SandboxBackend {
    pub fn id(self) -> &'static str {
        match self {
            Self::Psroot => "psroot",
            Self::Bubblewrap => "bubblewrap",
            Self::SandboxExec => "sandbox-exec",
            Self::Systemd => "systemd",
        }
    }

    /// What this backend really enforces.
    pub fn declared_layers(self) -> DeclaredLayers {
        let none = DeclaredLayers::default();
        match self {
            Self::Bubblewrap => DeclaredLayers {
                fs: FsIsolation::Full,
                pid_ns: true,
                net_ns: true,
                caps_drop: true,
                proc_mask: true,
                etc_synth: true,
                ..none
            },
            Self::Psroot => DeclaredLayers {
                fs: FsIsolation::Full,
                pid_ns: true,
                caps_drop: true,
                proc_mask: true,
                ..none
            },
            Self::SandboxExec => DeclaredLayers {
                fs: FsIsolation::Partial,
                net_ns: true,
                ..none
            },
            Self::Systemd => DeclaredLayers {
                cgroups: true,
                ..none
            },
        }
    }

    async fn probe(self, host: &Host) -> Availability {
        match self {
            Self::Psroot if host.os != Os::Windows => Availability::no("psroot is Windows-only"),
            Self::Psroot if psroot(host).is_none() => Availability::no(
                "psroot.exe not found (checked DOABLE_PSROOT_PATH, vendor/psroot/psroot.exe, and PATH)",
            ),
            Self::Bubblewrap => bubblewrap::probe(host).await,
            Self::SandboxExec if host.os != Os::Macos => Availability::no("macOS only"),
            Self::SandboxExec if !Path::new(seatbelt::SANDBOX_EXEC).exists() => {
                Availability::no("sandbox-exec not found")
            }
            Self::Systemd if host.os != Os::Linux => Availability::no("systemd-run is Linux-only"),
            Self::Systemd if host.which("systemd-run").is_none() => {
                Availability::no("systemd-run not found on PATH")
            }
            Self::Systemd if std::fs::File::open(CGROUP_CONTROLLERS).is_err() => Availability::no(
                format!("cgroup v2 delegation unavailable ({CGROUP_CONTROLLERS} not readable)"),
            ),
            Self::Psroot | Self::SandboxExec | Self::Systemd => Availability::YES,
        }
    }
}

const CGROUP_CONTROLLERS: &str = "/sys/fs/cgroup/cgroup.controllers";

/// The environment the profile grants.
fn child_env(host: &Host, profile: &SandboxProfile) -> IndexMap<String, String> {
    let mut env: IndexMap<String, String> = profile
        .env
        .allowlist
        .iter()
        .filter_map(|key| Some((key.clone(), host.var(key)?.to_owned())))
        .collect();
    env.extend(profile.env.inject.clone());
    env
}

fn seatbelt_profile(host: &Host, profile: &SandboxProfile) -> String {
    let mut readable: Vec<_> = profile
        .fs
        .read_only_binds
        .iter()
        .map(|bind| bind.host.clone())
        .collect();
    readable.extend(
        host.node()
            .and_then(|node| Some(node.parent()?.parent()?.to_owned())),
    );
    // Seatbelt filters paths instead of mounting, so a "tmpfs" is the host's own
    // directory. Granting /tmp would expose other programs' files.
    let writable = [profile.fs.root_dir.clone()];
    let net = match profile.ns.net {
        NetworkMode::None => seatbelt::Net::None,
        NetworkMode::Loopback => seatbelt::Net::Local,
        NetworkMode::EgressAllowlist | NetworkMode::Host => seatbelt::Net::Open,
    };
    seatbelt::confined(&readable, &writable, net)
}

/// The sandboxes of this host. Create one and share it: it remembers what works.
pub struct Sandboxes {
    host: Host,
    probed: [Mutex<Option<(Instant, Availability)>>; ALL.len()],
    layers: Layers,
    bwrap_sizes_tmpfs: OnceCell<bool>,
}

impl Sandboxes {
    pub fn new(host: Host) -> Self {
        Self {
            layers: Layers::default(),
            bwrap_sizes_tmpfs: OnceCell::new(),
            probed: Default::default(),
            host,
        }
    }

    pub fn host(&self) -> &Host {
        &self.host
    }

    /// Layers that work on top of any backend.
    pub fn layers(&self) -> &Layers {
        &self.layers
    }

    pub async fn available(&self, backend: SandboxBackend) -> Availability {
        // The lock also makes concurrent spawns share one probe.
        let mut probed = self.probed[backend as usize].lock().await;
        if let Some((at, known)) = &*probed
            && (known.ok || at.elapsed() < RETRY_UNAVAILABLE)
        {
            return known.clone();
        }
        let availability = backend.probe(&self.host).await;
        *probed = Some((Instant::now(), availability.clone()));
        availability
    }

    /// The named backend, or the best one that works. A named backend that does
    /// not work is an error: falling back could mean weaker isolation than the
    /// operator asked for.
    pub async fn resolve(&self, preferred: Option<&str>) -> Result<SandboxBackend, VaultError> {
        if let Some(id) = preferred {
            let backend = ALL
                .into_iter()
                .find(|backend| backend.id() == id)
                .ok_or_else(|| {
                    VaultError::BackendUnavailable(format!(
                        "Preferred sandbox backend \"{id}\" is not registered"
                    ))
                })?;
            return match self.available(backend).await.reason {
                None => Ok(backend),
                Some(reason) => Err(VaultError::BackendUnavailable(format!(
                    "Preferred sandbox backend \"{id}\" is unavailable: {reason}"
                ))),
            };
        }
        for backend in ALL {
            if self.available(backend).await.ok {
                return Ok(backend);
            }
        }
        Err(VaultError::BackendUnavailable(
            "No sandbox backend is available on this host".into(),
        ))
    }

    /// Translates a profile and a command into something to run. Nothing
    /// happens until the plan is started.
    pub async fn plan(
        &self,
        backend: SandboxBackend,
        profile: &SandboxProfile,
        command: &str,
        args: &[String],
    ) -> Result<SpawnPlan, VaultError> {
        let host = &self.host;
        let mut argv = match backend {
            SandboxBackend::Bubblewrap => {
                let sized = *self
                    .bwrap_sizes_tmpfs
                    .get_or_init(|| bubblewrap::supports_size(host))
                    .await;
                return bubblewrap::plan(host, profile, command, args, sized);
            }
            SandboxBackend::SandboxExec => vec![
                seatbelt::SANDBOX_EXEC.to_owned(),
                "-p".to_owned(),
                seatbelt_profile(host, profile),
            ],
            SandboxBackend::Systemd => {
                let limits = &profile.limits;
                let mut argv = vec![
                    "systemd-run".to_owned(),
                    "--user".to_owned(),
                    "--scope".to_owned(),
                    "-p".to_owned(),
                    format!("MemoryMax={}", limits.mem_bytes),
                    "-p".to_owned(),
                    format!("CPUQuota={}%", limits.cpu_quota_percent),
                    "-p".to_owned(),
                    format!("TasksMax={}", limits.nproc),
                ];
                if profile.ns.net != NetworkMode::Host {
                    argv.extend(["-p".to_owned(), "IPAddressDeny=any".to_owned()]);
                }
                argv.push("--".into());
                argv
            }
            SandboxBackend::Psroot => {
                let spec = serde_json::json!({
                    "rootDir": profile.fs.root_dir,
                    "masks": profile.fs.masks,
                    "memBytes": profile.limits.mem_bytes,
                    "cpuQuotaPercent": profile.limits.cpu_quota_percent,
                    "netPolicy": profile.ns.net,
                });
                vec![
                    psroot(host)
                        .unwrap_or_else(|| "psroot.exe".into())
                        .to_string_lossy()
                        .into_owned(),
                    "--profile-json".to_owned(),
                    spec.to_string(),
                    "--".to_owned(),
                ]
            }
        };
        argv.push(command.into());
        argv.extend_from_slice(args);
        Ok(SpawnPlan {
            argv,
            env: child_env(host, profile),
            files: None,
        })
    }

    /// Every backend and whether it works here.
    pub async fn probe_all(&self) -> IndexMap<&'static str, Availability> {
        let mut all = IndexMap::new();
        for backend in ALL {
            all.insert(backend.id(), self.available(backend).await);
        }
        all
    }
}
