//! `bwrap`: a private mount tree with the project at `/work`.

use std::path::Path;

use indexmap::IndexMap;

use super::{Availability, SpawnPlan, SynthDir, child_env};
use crate::{
    Host, Os,
    profile::{NetworkMode, ProcOverlay, SandboxProfile},
    types::VaultError,
};

/// First uid of the per-project users. Only root can switch to them.
const SANDBOX_UID_MIN: u32 = 10001;
/// Validates its arguments, switches user and runs `bwrap`.
const SANDBOX_SPAWN: &str = "/opt/doable/bin/sandbox-spawn";
const DEFAULT_PATH: &str = "/usr/local/bin:/usr/bin:/bin";

pub async fn probe(host: &Host) -> Availability {
    if host.os != Os::Linux {
        return Availability::no("linux-only backend");
    }
    if host.which("bwrap").is_none() {
        return Availability::no("bwrap binary not found");
    }
    // Creating the namespaces is the only proof: containers and hardened kernels
    // have the binary but refuse this.
    let args = [
        "--ro-bind",
        "/",
        "/",
        "--unshare-all",
        "--die-with-parent",
        "true",
    ];
    match host.probe("bwrap", &args).await {
        Some(output) if output.success => Availability::YES,
        Some(output) => Availability::no(format!(
            "bwrap cannot create a sandbox here: {}",
            output.stderr.trim()
        )),
        None => Availability::no("bwrap did not answer"),
    }
}

/// Arguments grouped the way `bwrap` reads them: later mounts cover earlier ones.
#[derive(Default)]
struct Argv(Vec<String>);

impl Argv {
    fn add<const N: usize>(&mut self, args: [&str; N]) {
        self.0.extend(args.map(str::to_owned));
    }
}

pub fn plan(
    host: &Host,
    profile: &SandboxProfile,
    command: &str,
    args: &[String],
    sized: bool,
) -> Result<SpawnPlan, VaultError> {
    let files = SynthDir::create(host)?;
    let mut argv = Argv::default();
    argv.add(["bwrap", "--die-with-parent", "--unshare-all"]);
    // With its own network the sandbox's dev server could not be reached. Host
    // firewall rules per sandbox user restrict what it can connect to.
    if matches!(
        profile.ns.net,
        NetworkMode::Host | NetworkMode::EgressAllowlist
    ) {
        argv.add(["--share-net"]);
    }
    argv.add(["--new-session", "--clearenv"]);
    for (key, value) in child_env(host, profile) {
        argv.add(["--setenv", &key, &value]);
    }

    argv.add(["--bind", &profile.fs.root_dir.to_string_lossy(), "/work"]);
    for bind in &profile.fs.read_only_binds {
        // Not every host has every one, such as /lib64 on arm64.
        argv.add(["--ro-bind-try", &bind.host.to_string_lossy(), &bind.jail]);
    }
    for mount in &profile.fs.tmpfs {
        if sized && mount.size_bytes > 0 {
            argv.add(["--size", &mount.size_bytes.to_string()]);
        }
        argv.add(["--tmpfs", &mount.jail]);
    }
    argv.add(["--proc", "/proc", "--dev", "/dev"]);

    let overlay = &profile.fs.proc_overlay;
    let mut synthetic: IndexMap<String, String> = proc_files(overlay)
        .map(|(name, content)| (format!("/proc/{name}"), content))
        .into();
    synthetic.extend(profile.fs.etc_synth.clone());
    for (path, content) in &synthetic {
        let file = files.write(&path.replace('/', "__"), content)?;
        argv.add(["--ro-bind", &file, path]);
    }
    for path in overlay.mask.iter().chain(&profile.fs.masks) {
        if synthetic.contains_key(path) {
            continue;
        }
        if path.starts_with("/proc/") {
            // procfs only accepts mounts on files it has.
            if Path::new(path).exists() {
                argv.add(["--ro-bind", "/dev/null", path]);
            }
        } else if Path::new(path).is_file() {
            argv.add(["--ro-bind", "/dev/null", path]);
        } else {
            argv.add(["--tmpfs", path]);
        }
    }

    argv.add(["--chdir", "/work"]);
    argv.add(["--uid", &profile.user.uid.to_string()]);
    argv.add(["--gid", &profile.user.gid.to_string()]);
    argv.add(["--hostname", "doable-jail"]);
    for capability in &profile.syscalls.caps_keep {
        argv.add(["--cap-add", capability]);
    }
    argv.add(["--", command]);
    argv.0.extend_from_slice(args);

    let mut argv = argv.0;
    if needs_sandbox_spawn(host, profile.user.uid) {
        let project = profile
            .fs
            .root_dir
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        // The helper only accepts bwrap by its full path.
        argv[0] = "/usr/bin/bwrap".into();
        argv.splice(
            0..0,
            [
                "sudo".to_owned(),
                "-n".to_owned(),
                SANDBOX_SPAWN.to_owned(),
                profile.user.uid.to_string(),
                project,
            ],
        );
    } else if host.euid == 0
        && profile.user.uid >= SANDBOX_UID_MIN
        && owns(profile.user.uid, &profile.fs.root_dir)
        && host.which("setpriv").is_some()
    {
        // In its user namespace the sandbox of root may not write what belongs
        // to the user of the project.
        let uid = profile.user.uid.to_string();
        let change = ["setpriv", "--reuid", &uid, "--regid", &uid, "--clear-groups", "--"];
        argv.splice(0..0, change.map(str::to_owned));
    }
    Ok(SpawnPlan {
        argv,
        // Only to find bwrap; the sandbox gets its own environment above.
        env: [(
            "PATH".to_owned(),
            host.var("PATH").unwrap_or(DEFAULT_PATH).to_owned(),
        )]
        .into(),
        files: Some(files),
    })
}

fn needs_sandbox_spawn(host: &Host, uid: u32) -> bool {
    host.os == Os::Linux
        && host.euid != 0
        && uid >= SANDBOX_UID_MIN
        // Absent from the default Docker image, where plain bwrap works.
        && Path::new(SANDBOX_SPAWN).exists()
        && host.which("sudo").is_some()
}

#[cfg(unix)]
fn owns(uid: u32, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).is_ok_and(|found| found.uid() == uid)
}

#[cfg(not(unix))]
fn owns(_: u32, _: &Path) -> bool {
    false
}

/// `--size` came with bubblewrap 0.7. Without it a sandbox can fill the
/// machine's memory through `/tmp`.
pub async fn supports_size(host: &Host) -> bool {
    host.probe("bwrap", &["--help"]).await.is_some_and(|help| {
        help.stdout.contains("--size BYTES") || help.stderr.contains("--size BYTES")
    })
}

fn proc_files(overlay: &ProcOverlay) -> [(&'static str, String); 4] {
    let cpu = &overlay.cpuinfo;
    let cpuinfo: Vec<String> = (0..cpu.cores)
        .map(|core| {
            format!(
                "processor\t: {core}\nvendor_id\t: GenuineSynthetic\nmodel name\t: {}\ncpu MHz\t\t: {}\ncache size\t: 256 KB\ncores\t\t: {}",
                cpu.model_name, cpu.mhz, cpu.cores
            )
        })
        .collect();
    let [one, five, fifteen] = overlay.loadavg;
    [
        ("cpuinfo", cpuinfo.join("\n\n") + "\n"),
        (
            "meminfo",
            format!(
                "MemTotal: {} kB\nMemAvailable: {} kB\nSwapTotal: 0 kB\n",
                overlay.meminfo.total_kb, overlay.meminfo.available_kb
            ),
        ),
        ("uptime", format!("{0} {0}\n", overlay.uptime_sec)),
        ("loadavg", format!("{one} {five} {fifteen} 0/1 1\n")),
    ]
}
