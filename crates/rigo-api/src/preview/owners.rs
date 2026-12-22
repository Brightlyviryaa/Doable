//! A user on the server for each project, so that the server of one project
//! cannot read or change the files of another.

use std::{
    collections::{HashMap, HashSet},
    env::var,
    fs::read_dir,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Duration,
};

use parking_lot::Mutex as Lock;
use tokio::{sync::OnceCell, task::spawn_blocking};
use uuid::Uuid;

use crate::{limits::OWN_TIMEOUT, run::run, sandbox::{CHANGES_USER, OWNERS}};

/// How this program may start others as another user.
#[derive(Clone, Copy, PartialEq)]
enum Way {
    Root,
    /// With a program that `sudo` allows, and nothing else.
    Allowed,
    Not,
}

#[derive(Default)]
pub struct Owners {
    way: OnceCell<Way>,
    /// Of projects whose server runs.
    used: Lock<HashMap<Uuid, u32>>,
}

async fn way() -> Way {
    if var("DOABLE_DEV_UID_DISABLED").is_ok_and(|value| value == "1") {
        return Way::Not;
    }
    if Path::new(CHANGES_USER).exists() {
        let asked = run(Path::new("/"), "sudo", &["-nl", CHANGES_USER], Duration::from_secs(2)).await;
        if asked.is_ok_and(|answer| answer.ok) {
            return Way::Allowed;
        }
    }
    if rustix::process::geteuid().is_root() { Way::Root } else { Way::Not }
}

/// Those that have a folder here, of a project that may not run now.
fn taken(projects: &Path) -> HashSet<u32> {
    let folders = read_dir(projects).into_iter().flatten().flatten();
    folders.filter_map(|folder| folder.metadata().ok()).map(|found| found.uid()).collect()
}

impl Owners {
    async fn way(&self) -> Way {
        *self.way.get_or_init(way).await
    }

    /// The user of a project, the same as before if it had one.
    pub async fn of(&self, project: Uuid, folder: &Path) -> Option<u32> {
        if self.way().await == Way::Not {
            return None;
        }
        if let Some(owner) = self.used.lock().get(&project) {
            return Some(*owner);
        }
        let before = crate::sandbox::owner(folder);
        let projects: PathBuf = folder.parent()?.into();
        let taken = spawn_blocking(move || taken(&projects)).await.unwrap_or_default();
        let mut used = self.used.lock();
        let mut is_free = |owner: &u32| !used.values().any(|other| other == owner);
        let owner = before
            .filter(&mut is_free)
            .or_else(|| OWNERS.clone().find(|owner| !taken.contains(owner) && is_free(owner)))
            .or_else(|| OWNERS.clone().find(&mut is_free))?;
        used.insert(project, owner);
        Some(owner)
    }

    pub fn release(&self, project: Uuid) {
        self.used.lock().remove(&project);
    }

    async fn change(&self, program: &str, args: &[&str]) -> Result<(), String> {
        let done = if self.way().await == Way::Allowed {
            let args: Vec<_> = ["-n", program].iter().chain(args).copied().collect();
            run(Path::new("/"), "sudo", &args, OWN_TIMEOUT).await?
        } else {
            run(Path::new("/"), program, args, OWN_TIMEOUT).await?
        };
        if done.ok { Ok(()) } else { Err(done.error) }
    }

    /// Makes files writable for this program again, which is not always root.
    pub async fn take_back(&self, folder: &Path) {
        let own = (rustix::process::geteuid().as_raw(), rustix::process::getegid().as_raw());
        let other = || std::fs::metadata(folder).is_ok_and(|found| found.uid() != own.0);
        if self.way().await == Way::Allowed && other() {
            let result = self.change("chown", &["-R", &format!("{}:{}", own.0, own.1), &folder.to_string_lossy()]).await;
            if let Err(error) = result {
                tracing::warn!("{} stays with another user: {error}", folder.display());
            }
        }
    }

    /// Gives the files to the user of the project. This program can still write
    /// them, through the group.
    pub async fn give(&self, folder: &Path, owner: u32) -> Result<(), String> {
        let group = rustix::process::getegid().as_raw();
        let path = folder.to_string_lossy();
        self.change("chown", &["-R", &format!("{owner}:{group}"), &path]).await?;
        if self.way().await == Way::Allowed {
            let shared = async {
                self.change("chmod", &["-R", "g+rwX", &path]).await?;
                self.change("find", &[&path, "-type", "d", "-exec", "chmod", "g+s", "{}", "+"]).await
            };
            if let Err(error) = shared.await {
                tracing::warn!("{path} is not shared with the group: {error}");
            }
        }
        match std::fs::metadata(folder) {
            Ok(found) if found.uid() == owner => Ok(()),
            Ok(found) => Err(format!("Sandbox UID mismatch — aborting spawn to avoid EACCES (expected={owner}, got={})", found.uid())),
            Err(error) => Err(error.to_string()),
        }
    }

    /// The command that starts another one as this user.
    pub async fn command(&self, owner: u32, project: Uuid, program: &str, args: &[String]) -> (String, Vec<String>) {
        let id = owner.to_string();
        let (first, mut all) = if self.way().await == Way::Allowed {
            ("sudo", vec!["-n".to_owned(), CHANGES_USER.into(), id, project.to_string(), program.into()])
        } else {
            let how = ["--reuid", &id, "--regid", &id, "--clear-groups", "--", program];
            ("setpriv", how.map(str::to_owned).into())
        };
        all.extend_from_slice(args);
        (first.into(), all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn projects_do_not_share_a_user() {
        let owners = Owners::default();
        owners.way.set(Way::Root).ok().unwrap();
        let projects = tempfile::tempdir().unwrap();
        let ids = [Uuid::from_u128(1), Uuid::from_u128(2)];
        let first = owners.of(ids[0], &projects.path().join("1")).await.unwrap();
        assert_eq!(owners.of(ids[0], &projects.path().join("1")).await, Some(first));
        assert_ne!(owners.of(ids[1], &projects.path().join("2")).await, Some(first));
        owners.release(ids[0]);
        assert_eq!(owners.used.lock().len(), 1);
    }
}
