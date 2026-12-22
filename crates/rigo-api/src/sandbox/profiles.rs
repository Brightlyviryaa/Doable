//! What a program of each kind may see and use.

use std::path::PathBuf;

use rigo_vault::{
    SandboxProfile, default_profile,
    profile::{
        Bind, CpuInfo, EnvPolicy, Filesystem, Limits, MemInfo, Namespaces, NetworkMode, NetworkRules, ProcOverlay,
        ScopeAction, SeccompAction, Syscalls, Tmpfs, User,
    },
};

use super::rules::System;

const MB: u64 = 1024 * 1024;
const GB: u64 = 1024 * MB;

/// Of `/proc`: about the server, not about the sandbox.
const HIDDEN: [&str; 14] = [
    "/proc/version", "/proc/partitions", "/proc/modules", "/proc/swaps", "/proc/stat", "/proc/diskstats", "/proc/mounts",
    "/proc/mountinfo", "/proc/mountstats", "/proc/interrupts", "/proc/cgroups", "/proc/kallsyms", "/proc/kcore",
    "/proc/keys",
];

/// A program, where, and for whom.
pub struct About {
    pub root: PathBuf,
    /// The user on the server that has the files, when the project has its own.
    pub owner: Option<u32>,
    pub extra: Vec<(String, String)>,
}

struct Kind {
    /// The name of its user, what the user is called, and its number.
    user: (&'static str, &'static str, u32),
    cores: u32,
    memory: u64,
    /// What it believes that there is, in kilobytes, and that is free.
    seen: (u64, u64),
    temporary: u64,
    cpu: u32,
    programs: u32,
    files: u32,
    seconds: u32,
    limit_ms: u64,
    hidden: &'static [&'static str],
    kept: &'static [&'static str],
    set: &'static [(&'static str, &'static str)],
}

fn kind(key: &str, about: &About) -> Option<Kind> {
    let common = Kind {
        user: ("", "", 0), cores: 2, memory: GB, seen: (1024 * 1024, 512 * 1024), temporary: 500 * MB, cpu: 100,
        programs: 512, files: 8192, seconds: 600, limit_ms: 600_000, hidden: &[], kept: &["PATH", "LANG", "HOME"], set: &[],
    };
    Some(match key {
        // The AI's commands: the least of all.
        "ai-bash" => Kind {
            user: ("project", "project", about.owner.unwrap_or(65534)),
            cores: 1, memory: 256 * MB, seen: (512 * 1024, 256 * 1024), temporary: 100 * MB, cpu: 50, programs: 64,
            files: 1024, seconds: 60, limit_ms: 60_000,
            hidden: &["/sys/devices", "/sys/class/dmi", "/sys/firmware", "/dev/kmsg", "/dev/mem", "/dev/kvm"],
            kept: &["PATH", "LANG", "LC_ALL", "HOME", "TERM"],
            ..common
        },
        "vite-preview" => Kind {
            // Without a user of its own, one of a thousand, by the project.
            user: ("preview", "preview", about.owner.unwrap_or_else(|| {
                let first = about.root.file_name().and_then(|name| name.as_encoded_bytes().first().copied());
                9000 + u32::from(first.unwrap_or(0))
            })),
            memory: 512 * MB, cpu: 75, programs: 256, files: 4096, seconds: 0, limit_ms: 0,
            kept: &["PATH", "LANG", "LC_ALL", "HOME", "TERM", "NODE_ENV"],
            set: &[("NODE_ENV", "development")],
            ..common
        },
        "install" => Kind { user: ("installer", "", 9500), ..common },
        "build" => Kind {
            user: ("builder", "", 9501),
            // Large React projects need 2 to 3 GB. Node looks at what it sees to
            // decide how much it may use, so that has to agree.
            memory: 6 * GB, seen: (6 * 1024 * 1024, 6 * 1024 * 1024), temporary: GB, seconds: 300, limit_ms: 300_000,
            kept: &["PATH", "LANG", "HOME", "NODE_ENV", "NODE_OPTIONS"],
            set: &[("NODE_ENV", "production"), ("NODE_OPTIONS", "--max-old-space-size=4096")],
            ..common
        },
        _ => return None,
    })
}

fn owned(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

/// `cache` is where npm keeps what it downloaded.
pub fn profile(key: &str, about: &About, rules: &System, cache: &str) -> SandboxProfile {
    let Some(kind) = kind(key, about) else { return default_profile(key, &about.root) };
    let (name, called, uid) = kind.user;
    let shown = if matches!(key, "install" | "build") { name } else { called };
    let line = |called: &str| format!("{name}:x:{uid}:{uid}:{called}:/work:/bin/sh");
    let bind = |host: &str, jail: &str| Bind { host: host.into(), jail: jail.into() };
    let shared = ["/usr", "/bin", "/lib", "/lib64", "/etc/ssl/certs"].map(|path| bind(path, path));
    let mut inject = indexmap::IndexMap::new();
    // What the project has goes first, so it never replaces what follows.
    if key == "vite-preview" {
        inject.extend(about.extra.iter().cloned());
    }
    let own = [("HOME", "/work"), ("PWD", "/work"), ("USER", name), ("PATH", "/usr/local/bin:/usr/bin:/bin")];
    inject.extend(own.iter().chain(kind.set).map(|(name, value)| ((*name).to_owned(), (*value).to_owned())));
    SandboxProfile {
        id: key.into(),
        fs: Filesystem {
            root_dir: about.root.clone(),
            read_only_binds: shared.into_iter().chain([bind(cache, "/.npm-cache")]).collect(),
            tmpfs: vec![
                Tmpfs { jail: "/tmp".into(), size_bytes: kind.temporary },
                Tmpfs { jail: "/run".into(), size_bytes: 10 * MB },
            ],
            proc_overlay: ProcOverlay {
                cpuinfo: CpuInfo { cores: kind.cores, model_name: "Synthetic CPU".into(), mhz: 1000.0 },
                meminfo: MemInfo { total_kb: kind.seen.0, available_kb: kind.seen.1 },
                uptime_sec: 1.0,
                loadavg: [0.0; 3],
                mask: owned(&HIDDEN),
            },
            etc_synth: [
                ("/etc/passwd", format!("{}\nroot:x:0:0:root:/root:/bin/sh\n", line(shown))),
                ("/etc/group", format!("{name}:x:{uid}:\nroot:x:0:\n")),
                ("/etc/hostname", format!("{name}\n")),
                ("/etc/resolv.conf", "nameserver 127.0.0.1\n".into()),
                ("/etc/os-release", "NAME=Doable\nID=doable\n".into()),
            ]
            .map(|(path, content)| (path.to_owned(), content))
            .into(),
            masks: [&["/opt/doable", "/home", "/root", "/var/lib/dpkg", "/var/log"], kind.hidden].into_iter().flat_map(owned).collect(),
        },
        ns: Namespaces { pid: true, net: NetworkMode::EgressAllowlist, uts: true, ipc: true, user: true },
        user: User { uid, gid: uid, passwd: [(uid, line(called))].into() },
        syscalls: Syscalls {
            caps_keep: Vec::new(),
            seccomp_default: SeccompAction::Errno,
            seccomp_deny: rules.calls.clone(),
            seccomp_allow: None,
        },
        limits: Limits {
            mem_bytes: kind.memory,
            cpu_quota_percent: kind.cpu,
            nproc: kind.programs,
            nofile: kind.files,
            cpu_time_seconds: kind.seconds.into(),
        },
        network: NetworkRules {
            default_action: ScopeAction::Deny,
            allow: rules.hosts(key, "allow"),
            deny: rules.never.iter().cloned().chain(rules.hosts(key, "deny")).collect(),
        },
        env: EnvPolicy { allowlist: owned(kind.kept), inject },
        timeout_ms: kind.limit_ms,
    }
}
