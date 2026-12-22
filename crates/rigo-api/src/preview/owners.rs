//! A user on the server for each project, so that the server of one project
//! cannot read or change the files of another.

use std::{
    collections::{HashMap, HashSet},
    env::var,
    fs::{Permissions, read_dir},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

use indexmap::IndexMap;
use parking_lot::Mutex as Lock;
use rigo_vault::JailedProcess;
use tokio::{sync::OnceCell, task::spawn_blocking};
use uuid::Uuid;

use crate::{
    limits::{OWN_TIMEOUT, PREVIEW_STOP, SYSTEM_TIMEOUT},
    run::run,
    sandbox::{CHANGES_USER, OWNERS},
};

/// How this program may start others as another user.
#[derive(Clone, Copy, PartialEq)]
enum Way {
    Root,
    /// With a program that `sudo` allows, and nothing else.
    Allowed,
    Not,
}

/// What of a project runs as its user.
#[derive(Clone, Copy, PartialEq)]
pub enum Part {
    Preview,
    Build,
    /// The server of a published project.
    Site,
    /// The database of the app.
    Data,
}

#[derive(Default)]
pub struct Owners {
    way: OnceCell<Way>,
    /// Of projects of which something runs.
    used: Lock<HashMap<Uuid, (u32, Vec<Part>)>>,
}

/// The only program that the helper starts, by this name.
const NODE: &str = "/usr/bin/node";
/// `sudo` passes on no environment, and everybody can see arguments, so it is in
/// a file that is gone as soon as it was read.
const WITH_ENVIRONMENT: &str = "const f=process.argv.splice(1,1)[0],s=require('fs');\
    Object.assign(process.env,JSON.parse(s.readFileSync(f,'utf8')));s.rmSync(f);\
    process.execArgv.length=0;\
    if(process.argv[1]==='-e')eval(process.argv.splice(1,2)[1]);else import(require('url').pathToFileURL(process.argv[1]))";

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
    pub async fn of(&self, project: Uuid, folder: &Path, part: Part) -> Option<u32> {
        if self.way().await == Way::Not {
            return None;
        }
        let known = |used: &mut HashMap<Uuid, (u32, Vec<Part>)>| {
            let (owner, parts) = used.get_mut(&project)?;
            if !parts.contains(&part) {
                parts.push(part);
            }
            Some(*owner)
        };
        if let Some(owner) = known(&mut self.used.lock()) {
            return Some(owner);
        }
        let before = crate::sandbox::owner(folder);
        let projects: PathBuf = folder.parent()?.into();
        let taken = spawn_blocking(move || taken(&projects)).await.unwrap_or_default();
        let mut used = self.used.lock();
        if let Some(owner) = known(&mut used) {
            return Some(owner);
        }
        // This program can have such a number too.
        let own = rustix::process::geteuid().as_raw();
        let mut is_free = |owner: &u32| *owner != own && !used.values().any(|(other, _)| other == owner);
        let owner = before
            .filter(&mut is_free)
            .or_else(|| OWNERS.clone().find(|owner| !taken.contains(owner) && is_free(owner)))
            .or_else(|| OWNERS.clone().find(&mut is_free))?;
        used.insert(project, (owner, vec![part]));
        Some(owner)
    }

    /// Something of an earlier run of this program still runs as this user.
    pub fn found(&self, project: Uuid, owner: u32, part: Part) {
        let mut used = self.used.lock();
        let (_, parts) = used.entry(project).or_insert((owner, Vec::new()));
        if !parts.contains(&part) {
            parts.push(part);
        }
    }

    pub fn release(&self, project: Uuid, part: Part) {
        let mut used = self.used.lock();
        if let Some((_, parts)) = used.get_mut(&project) {
            parts.retain(|other| *other != part);
            if parts.is_empty() {
                used.remove(&project);
            }
        }
    }

    /// The user of a project of which something runs.
    pub fn now(&self, project: Uuid) -> Option<u32> {
        self.used.lock().get(&project).map(|(owner, _)| *owner)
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
            self.keep_data(folder).await;
        }
    }

    /// The database goes on, with its files.
    async fn keep_data(&self, folder: &Path) {
        let project = folder.file_name().and_then(|name| name.to_str()?.parse().ok());
        let owner = project.and_then(|project| {
            let used = self.used.lock();
            used.get(&project).filter(|(_, parts)| parts.contains(&Part::Data)).map(|(owner, _)| *owner)
        });
        let Some(owner) = owner else { return };
        let _ = std::fs::set_permissions(folder, Permissions::from_mode(0o2771));
        if let Err(error) = self.give(&folder.join(".doable"), owner).await {
            tracing::warn!("the database in {} cannot go on: {error}", folder.display());
        }
    }

    /// Gives the files to the user of the project. This program can still write
    /// them, through the group.
    pub async fn give(&self, folder: &Path, owner: u32) -> Result<(), String> {
        let group = rustix::process::getegid().as_raw();
        let path = folder.to_string_lossy();
        // Other projects have nothing to read there. It fails if it was given before.
        let _ = std::fs::set_permissions(folder, Permissions::from_mode(0o2770));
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

    /// The command that starts Node as this user, with some arguments.
    pub async fn command(
        &self, owner: u32, (project, folder, part): (Uuid, &Path, Part), args: &[String], env: &IndexMap<String, String>,
    ) -> Result<(String, Vec<String>), String> {
        let id = owner.to_string();
        if self.way().await != Way::Allowed {
            let how = ["--reuid", &id, "--regid", &id, "--clear-groups", "--", "node"];
            return Ok(("setpriv".into(), how.map(str::to_owned).into_iter().chain(args.iter().cloned()).collect()));
        }
        let name = match part {
            Part::Preview => "preview",
            Part::Build => "build",
            Part::Site => "site",
            Part::Data => "data",
        };
        let file = folder.join(format!(".env.{name}.json"));
        let text = serde_json::to_vec(env).map_err(|error| error.to_string())?;
        let write = || {
            use std::{io::Write, os::unix::fs::OpenOptionsExt};
            let _ = std::fs::remove_file(&file);
            let mut out = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&file)?;
            out.write_all(&text)
        };
        write().map_err(|error| format!("{}: {error}", file.display()))?;
        self.change("chown", &["-R", &format!("{id}:{id}"), &file.to_string_lossy()]).await?;
        let mut all = vec!["-n".to_owned(), CHANGES_USER.into(), id, project.to_string(), NODE.into()];
        // These are for the start of Node, which is before the file is read.
        all.extend(env.get("NODE_OPTIONS").into_iter().flat_map(|own| own.split_whitespace()).map(str::to_owned));
        all.extend(["-e", WITH_ENVIRONMENT, &file.to_string_lossy()].map(str::to_owned));
        all.extend_from_slice(args);
        Ok(("sudo".into(), all))
    }

    /// Asks a process and all that it started to stop, or stops them.
    pub async fn signal(&self, owner: Option<u32>, project: Uuid, leader: u32, now: bool) {
        use rustix::process::{Pid, Signal, kill_process_group};
        if let Some(owner) = owner.filter(|_| *self.way.get().unwrap_or(&Way::Not) == Way::Allowed) {
            // This program may not do that to another user.
            let how = format!("process.kill(-{leader},'{}')", if now { "SIGKILL" } else { "SIGTERM" });
            let args = ["-n", CHANGES_USER, &owner.to_string(), &project.to_string(), NODE, "-e", &how];
            if let Err(error) = run(Path::new("/"), "sudo", &args, SYSTEM_TIMEOUT).await {
                tracing::warn!("cannot stop what runs for project {project}: {error}");
            }
        }
        if let Some(leader) = i32::try_from(leader).ok().filter(|leader| *leader > 1).and_then(Pid::from_raw) {
            // Fails when nothing is left.
            let _ = kill_process_group(leader, if now { Signal::KILL } else { Signal::TERM });
        }
    }

    /// Ends a process with all that it started.
    pub async fn end(&self, process: JailedProcess, project: Uuid) {
        let pid = process.pid();
        let _ = process.shutdown(PREVIEW_STOP).await;
        if let (Some(pid), Some(owner), Some(Way::Allowed)) = (pid, self.now(project), self.way.get()) {
            // When `sudo` is stopped, what it started may go on.
            self.signal(Some(owner), project, pid, true).await;
        }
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
        let of = async |id: usize, part| owners.of(ids[id], &projects.path().join(id.to_string()), part).await;
        let first = of(0, Part::Preview).await.unwrap();
        assert_eq!(of(0, Part::Build).await, Some(first));
        assert_ne!(of(1, Part::Build).await, Some(first));
        owners.release(ids[0], Part::Preview);
        // Something still runs as this user.
        assert_eq!(owners.now(ids[0]), Some(first));
        owners.release(ids[0], Part::Build);
        assert_eq!((owners.now(ids[0]), owners.used.lock().len()), (None, 1));
    }
}
