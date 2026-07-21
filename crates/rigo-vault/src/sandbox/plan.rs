use std::{
    io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use indexmap::IndexMap;
use tracing::warn;

use crate::{Host, JailedProcess, StdioMode};

const PREFIX: &str = "doable-bwrap-synth-";
/// Bind mounts keep the content alive, so files are only needed while a sandbox
/// starts.
const STALE_AFTER: Duration = Duration::from_secs(3600);

/// A command ready to run, with the files it needs.
#[derive(Debug)]
pub struct SpawnPlan {
    pub argv: Vec<String>,
    pub env: IndexMap<String, String>,
    pub(super) files: Option<SynthDir>,
}

impl SpawnPlan {
    /// Runs the command as it is. Only for hosts where isolation is switched off.
    pub fn unconfined(command: &str, args: &[String], env: IndexMap<String, String>) -> Self {
        Self {
            argv: std::iter::once(command.to_owned())
                .chain(args.iter().cloned())
                .collect(),
            env,
            files: None,
        }
    }

    pub fn start(self, cwd: &Path, stdio: StdioMode) -> io::Result<JailedProcess> {
        let (program, args) = self
            .argv
            .split_first()
            .ok_or_else(|| io::Error::other("Sandbox backend returned empty argv"))?;
        JailedProcess::spawn(program, args, cwd, &self.env, stdio, self.files)
    }
}

/// A private directory with generated files, removed when dropped.
#[derive(Debug)]
pub struct SynthDir(PathBuf);

impl SynthDir {
    pub(super) fn create(host: &Host) -> io::Result<Self> {
        let mut suffix = [0; 16];
        getrandom::fill(&mut suffix).map_err(io::Error::other)?;
        let path = host
            .temp_dir
            .join(format!("{PREFIX}{}", hex::encode(suffix)));
        // Fails if it exists: the temporary directory is shared, and following
        // someone else's link would write files where they want them.
        std::fs::create_dir(&path)?;
        let dir = Self(path);
        dir.share(&dir.0, 0o755)?;
        Ok(dir)
    }

    /// Writes a file and returns its path.
    pub(super) fn write(&self, name: &str, content: &str) -> io::Result<String> {
        let path = self.0.join(name);
        std::fs::write(&path, content)?;
        self.share(&path, 0o644)?;
        Ok(path.to_string_lossy().into_owned())
    }

    /// The sandbox runs as another user, so a strict umask must not apply.
    #[cfg(unix)]
    fn share(&self, path: &Path, mode: u32) -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
    }

    #[cfg(not(unix))]
    fn share(&self, _: &Path, _: u32) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for SynthDir {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            warn!("could not remove {}: {error}", self.0.display());
        }
    }
}

/// Removes files left by a process that was killed before it could clean up.
/// Call once at startup.
pub fn sweep_stale_files(host: &Host) {
    let Ok(entries) = std::fs::read_dir(&host.temp_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let ours = entry.file_name().to_string_lossy().starts_with(PREFIX)
            && entry.file_type().is_ok_and(|kind| kind.is_dir());
        let stale = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .is_ok_and(|modified| {
                SystemTime::now()
                    .duration_since(modified)
                    .is_ok_and(|age| age > STALE_AFTER)
            });
        if ours && stale {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}
