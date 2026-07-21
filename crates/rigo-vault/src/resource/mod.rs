//! OS resource limits, one backend per mechanism.
//!
//! [`ResourceBackend::wrap_spawn`] adds limits only. [`ResourceBackend::wrap_exec`]
//! also confines the command to a directory where the platform can do that.

mod bubblewrap;
pub(crate) mod seatbelt;
mod systemd;
mod windows;

use std::path::Path;

use indexmap::IndexMap;
use tracing::warn;
pub(crate) use windows::psroot;

use crate::{
    Host, Os,
    types::{ResourceLimits, VaultError, WrappedCommand},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceBackend {
    /// Linux cgroups through `systemd-run`.
    Systemd,
    /// Windows AppContainer and job objects through `psroot.exe`.
    Psroot,
    /// Linux unprivileged namespaces through `bwrap`.
    Bubblewrap,
    /// Windows job objects through PowerShell.
    Windows,
    /// macOS Seatbelt.
    SandboxExec,
    /// Apple's `container` CLI. Opt-in.
    AppleContainer,
    /// V8 heap limit only.
    WindowsHeap,
    /// gVisor's `runsc`. Opt-in.
    Gvisor,
    /// No limits.
    Direct,
}

/// Best first.
const ALL: [ResourceBackend; 9] = [
    ResourceBackend::Systemd,
    ResourceBackend::Psroot,
    ResourceBackend::Bubblewrap,
    ResourceBackend::Windows,
    ResourceBackend::SandboxExec,
    ResourceBackend::AppleContainer,
    ResourceBackend::WindowsHeap,
    ResourceBackend::Gvisor,
    ResourceBackend::Direct,
];

impl ResourceBackend {
    pub fn name(self) -> &'static str {
        match self {
            Self::Systemd => "systemd",
            Self::Psroot => "psroot",
            Self::Bubblewrap => "bubblewrap",
            Self::Windows => "windows",
            Self::SandboxExec => "sandbox-exec",
            Self::AppleContainer => "apple-container",
            Self::WindowsHeap => "win-heap",
            Self::Gvisor => "gvisor",
            Self::Direct => "direct",
        }
    }

    /// Whether the OS enforces anything, as opposed to the process itself.
    pub fn isolates(self) -> bool {
        !matches!(self, Self::Direct | Self::WindowsHeap)
    }

    /// Whether this backend works here. Tries the real thing where having the
    /// binary is no proof.
    pub async fn available(self, host: &Host) -> bool {
        let hardened = host.var("DOVAULT_PROFILE") == Some("hardened");
        match self {
            Self::Systemd => host.os == Os::Linux && systemd::works(host).await,
            Self::Bubblewrap => host.os == Os::Linux && bubblewrap::works(host).await,
            Self::Gvisor => {
                host.os == Os::Linux
                    && (hardened || host.var("DOVAULT_BACKEND") == Some("gvisor"))
                    && host.which("runsc").is_some()
            }
            Self::SandboxExec => host.os == Os::Macos && Path::new(seatbelt::SANDBOX_EXEC).exists(),
            Self::AppleContainer => {
                host.os == Os::Macos
                    && host.arm64
                    && hardened
                    && host.which("container").is_some()
                    && seatbelt::macos_15_or_newer(host).await
            }
            Self::Psroot => host.os == Os::Windows && windows::psroot(host).is_some(),
            Self::Windows => {
                host.os == Os::Windows
                    && host
                        .probe(
                            "powershell.exe",
                            &["-NoProfile", "-Command", "$PSVersionTable.PSVersion"],
                        )
                        .await
                        .is_some_and(|output| output.success)
            }
            Self::WindowsHeap => host.os == Os::Windows,
            Self::Direct => true,
        }
    }

    /// The preferred backend if it works here, otherwise the best one that does.
    pub async fn detect(host: &Host, preferred: Option<&str>) -> Self {
        if let Some(name) = preferred.filter(|name| *name != "auto") {
            match ALL.into_iter().find(|backend| backend.name() == name) {
                Some(backend) if backend.available(host).await => return backend,
                Some(_) => warn!("sandbox backend {name:?} does not work here, choosing another"),
                None => warn!("there is no sandbox backend {name:?}, choosing another"),
            }
        }
        for backend in ALL {
            if backend.available(host).await {
                return backend;
            }
        }
        Self::Direct
    }

    /// Adds resource limits. The process keeps its access to files.
    pub fn wrap_spawn(
        self,
        host: &Host,
        command: &str,
        args: &[String],
        limits: &ResourceLimits,
        block_network: bool,
    ) -> Result<WrappedCommand, VaultError> {
        self.wrap(host, command, args, limits, block_network, None)
    }

    /// Adds resource limits and, where possible, confines writes to `jail`.
    pub fn wrap_exec(
        self,
        host: &Host,
        command: &str,
        args: &[String],
        limits: &ResourceLimits,
        block_network: bool,
        jail: &Path,
    ) -> Result<WrappedCommand, VaultError> {
        self.wrap(host, command, args, limits, block_network, Some(jail))
    }

    fn wrap(
        self,
        host: &Host,
        command: &str,
        args: &[String],
        limits: &ResourceLimits,
        block_network: bool,
        jail: Option<&Path>,
    ) -> Result<WrappedCommand, VaultError> {
        let request = Request {
            host,
            command,
            args,
            limits,
            block_network,
            jail,
        };
        Ok(match self {
            Self::Systemd => systemd::wrap(&request),
            Self::Bubblewrap => bubblewrap::wrap(&request),
            Self::SandboxExec => seatbelt::wrap(&request),
            Self::AppleContainer => seatbelt::wrap_container(&request),
            Self::Psroot => windows::wrap_psroot(&request),
            Self::Windows => windows::wrap(&request)?,
            Self::WindowsHeap => windows::wrap_heap(&request),
            Self::Gvisor => {
                let mut prefix = vec!["do".to_owned()];
                if let Some(jail) = jail {
                    prefix.extend(["--rootfs".to_owned(), jail.to_string_lossy().into_owned()]);
                }
                prefix.push("--".into());
                request.behind("runsc", prefix)
            }
            Self::Direct => request.unchanged(),
        })
    }
}

pub(crate) struct Request<'a> {
    host: &'a Host,
    command: &'a str,
    args: &'a [String],
    limits: &'a ResourceLimits,
    block_network: bool,
    jail: Option<&'a Path>,
}

impl Request<'_> {
    fn unchanged(&self) -> WrappedCommand {
        WrappedCommand {
            command: self.command.into(),
            args: self.args.to_vec(),
            env: IndexMap::new(),
        }
    }

    /// `program prefix... command args...`
    fn behind(&self, program: &str, mut prefix: Vec<String>) -> WrappedCommand {
        prefix.push(self.command.into());
        prefix.extend_from_slice(self.args);
        WrappedCommand {
            command: program.into(),
            args: prefix,
            env: IndexMap::new(),
        }
    }

    /// Points HTTP clients at a dead proxy. A second line of defence only: a
    /// program is free to ignore it.
    fn proxy_env(&self) -> IndexMap<String, String> {
        if !self.block_network {
            return IndexMap::new();
        }
        const DEAD: &str = "http://0.0.0.0:1";
        const LOCAL: &str = "localhost,127.0.0.1,::1";
        [
            ("HTTP_PROXY", DEAD),
            ("HTTPS_PROXY", DEAD),
            ("http_proxy", DEAD),
            ("https_proxy", DEAD),
            ("NO_PROXY", LOCAL),
            ("no_proxy", LOCAL),
        ]
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .into()
    }
}
