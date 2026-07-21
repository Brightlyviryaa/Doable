//! What the machine looks like: OS, environment and installed tools.
//!
//! Everything that would read global state goes through here, so command
//! building can be tested for any OS from any OS.

use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use tokio::process::Command;

/// Tools are probed at startup; a hung one must not hang us.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Linux,
    Macos,
    Windows,
    Other,
}

#[derive(Clone, Debug)]
pub struct Host {
    pub os: Os,
    pub arm64: bool,
    pub euid: u32,
    pub temp_dir: PathBuf,
    env: BTreeMap<String, String>,
}

pub struct ProbeOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

impl Host {
    /// The machine we run on, with the environment as it is now.
    pub fn current() -> Self {
        let os = match std::env::consts::OS {
            "linux" => Os::Linux,
            "macos" => Os::Macos,
            "windows" => Os::Windows,
            _ => Os::Other,
        };
        #[cfg(unix)]
        let euid = rustix::process::geteuid().as_raw();
        #[cfg(not(unix))]
        let euid = 0;
        Self {
            os,
            arm64: std::env::consts::ARCH == "aarch64",
            euid,
            // Joining an empty component drops a trailing slash.
            temp_dir: std::env::temp_dir().components().collect(),
            env: std::env::vars_os()
                .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
                .collect(),
        }
    }

    /// The same host with one variable set, or removed when `value` is `None`.
    pub fn with_env(mut self, key: &str, value: Option<&str>) -> Self {
        match value {
            Some(value) => self.env.insert(key.into(), value.into()),
            None => self.env.remove(key),
        };
        self
    }

    pub fn var(&self, key: &str) -> Option<&str> {
        self.env.get(key).map(String::as_str)
    }

    /// Finds an executable on `PATH`.
    pub fn which(&self, name: &str) -> Option<PathBuf> {
        let extensions: &[&str] = if self.os == Os::Windows {
            &["", ".exe", ".cmd", ".bat"]
        } else {
            &[""]
        };
        std::env::split_paths(self.var("PATH")?)
            .flat_map(|dir| {
                extensions
                    .iter()
                    .map(move |ext| dir.join(format!("{name}{ext}")))
            })
            .find(|path| is_executable(path))
    }

    /// The Node.js binary for jailed scripts.
    pub fn node(&self) -> Option<PathBuf> {
        let found = match self.var("RIGO_NODE_PATH") {
            Some(path) => PathBuf::from(path),
            None => self.which("node")?,
        };
        std::fs::canonicalize(found).ok()
    }

    /// Runs a short command to see what it can do. `None` if it cannot start or
    /// does not finish in time.
    pub async fn probe(&self, program: &str, args: &[&str]) -> Option<ProbeOutput> {
        let output = Command::new(program)
            .args(args)
            .env_clear()
            .envs(&self.env)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output();
        let output = tokio::time::timeout(PROBE_TIMEOUT, output)
            .await
            .ok()?
            .ok()?;
        Some(ProbeOutput {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    meta.is_file()
}

/// Joins and removes `.` and `..` without touching the disk, like Node's
/// `path.resolve`.
pub fn resolve(base: &Path, path: impl AsRef<Path>) -> PathBuf {
    let mut out = PathBuf::new();
    for part in base.join(path).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    out.components().next_back(),
                    None | Some(Component::RootDir | Component::Prefix(_))
                ) {
                    out.pop();
                }
            }
            part => out.push(part),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_like_node() {
        let base = Path::new("/a/b");
        assert_eq!(resolve(base, "c"), Path::new("/a/b/c"));
        assert_eq!(resolve(base, "../x/./y"), Path::new("/a/x/y"));
        assert_eq!(resolve(base, "../../../../etc"), Path::new("/etc"));
        assert_eq!(resolve(base, "/abs/../z"), Path::new("/z"));
    }

    #[test]
    fn finds_tools_on_path() {
        let host = Host::current();
        assert!(host.which("sh").is_some_and(|p| p.is_absolute()));
        assert!(host.which("no-such-tool-here").is_none());
        assert!(host.with_env("PATH", None).which("sh").is_none());
    }
}
