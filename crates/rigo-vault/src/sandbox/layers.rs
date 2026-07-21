//! Isolation layers: what a backend enforces, what a profile asks for, and the
//! difference between the two.

use std::path::Path;

use serde::Serialize;
use tokio::sync::OnceCell;
use tracing::warn;

use crate::{
    Host, Os,
    profile::{NetworkMode, SandboxProfile},
    types::VaultError,
};

const APPARMOR_PROFILES: &str = "/sys/kernel/security/apparmor/profiles";
const SELINUX: &str = "/sys/fs/selinux/enforce";
const APPARMOR_PROFILE: &str = "/etc/apparmor.d/doable-ai-bash";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FsIsolation {
    /// A separate mount tree.
    Full,
    /// Path rules on the host's tree.
    Partial,
    #[default]
    None,
}

/// What a backend enforces by itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeclaredLayers {
    pub fs: FsIsolation,
    pub pid_ns: bool,
    pub net_ns: bool,
    pub seccomp: bool,
    pub cgroups: bool,
    pub caps_drop: bool,
    pub proc_mask: bool,
    pub etc_synth: bool,
    pub landlock: bool,
    pub nft_egress: bool,
}

impl DeclaredLayers {
    /// Layers the profile asks for that nothing here enforces. Reported, so that
    /// an audit log never claims protection that is not there.
    pub fn missing(&self, host: &Host, profile: &SandboxProfile) -> Vec<&'static str> {
        let linux = host.os == Os::Linux;
        let limits = &profile.limits;
        [
            ("proc-mask", !self.proc_mask),
            (
                "etc-synth",
                !self.etc_synth && !profile.user.passwd.is_empty(),
            ),
            (
                "seccomp-bpf",
                !self.seccomp && !profile.syscalls.seccomp_deny.is_empty(),
            ),
            (
                "landlock",
                linux && !self.landlock && self.fs != FsIsolation::Full,
            ),
            (
                "nft-egress",
                linux && !self.nft_egress && profile.ns.net == NetworkMode::EgressAllowlist,
            ),
            (
                "cgroup-cap",
                !self.cgroups && (limits.mem_bytes > 0 || limits.cpu_quota_percent > 0),
            ),
        ]
        .into_iter()
        .filter_map(|(layer, missing)| missing.then_some(layer))
        .collect()
    }
}

/// Layers we add ourselves, independent of the backend.
#[derive(Default)]
pub struct Layers {
    mac_loaded: OnceCell<()>,
}

impl Layers {
    /// Loads the mandatory access control profile, once per process. Under
    /// `staging` and `prod` hardening a host without any such system is refused.
    pub async fn load_mac_profile(&self, host: &Host) -> Result<(), VaultError> {
        let disabled = host
            .var("DOABLE_COMPOSERS_DISABLED")
            .is_some_and(|list| list.split(',').any(|layer| layer.trim() == "mac-profile"));
        if host.os != Os::Linux || disabled {
            return Ok(());
        }
        self.mac_loaded
            .get_or_try_init(async || {
                if Path::new(APPARMOR_PROFILES).exists() {
                    load_apparmor(host).await;
                    return Ok(());
                }
                if Path::new(SELINUX).exists() {
                    warn!("SELinux is active but there is no policy for sandboxes yet");
                    return Ok(());
                }
                let hardening = host.var("DOABLE_HARDENING_LEVEL").unwrap_or_default();
                if matches!(hardening, "staging" | "prod")
                    && host.var("DOABLE_ALLOW_NO_MAC") != Some("1")
                {
                    return Err(VaultError::Layer {
                        layer: "mac-profile",
                        message: format!(
                            "no MAC system (AppArmor/SELinux) present in DOABLE_HARDENING_LEVEL={hardening}; set DOABLE_ALLOW_NO_MAC=1 to override"
                        ),
                    });
                }
                warn!("no MAC system present; relying on the sandbox alone");
                Ok(())
            })
            .await
            .copied()
    }
}

async fn load_apparmor(host: &Host) {
    if !Path::new(APPARMOR_PROFILE).exists() {
        warn!("AppArmor profile {APPARMOR_PROFILE} missing; server-setup.sh installs it");
        return;
    }
    match host
        .probe("apparmor_parser", &["-r", APPARMOR_PROFILE])
        .await
    {
        Some(output) if output.success => {}
        Some(output) => warn!(
            "could not load {APPARMOR_PROFILE}: {}",
            output.stderr.trim()
        ),
        None => warn!("could not run apparmor_parser"),
    }
}
