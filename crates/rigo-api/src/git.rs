//! The history of a project, which is a git repository in its folder.

use std::{
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    sync::{Mutex, MutexGuard},
    time::sleep,
};

use crate::{
    files::is_secret,
    limits::{GIT_TIMEOUT, REMOTE_TIMEOUT, MAX_COMPARED, MAX_COMPARED_FILES},
    run::{run, run_with},
};

type Result<T, E = String> = std::result::Result<T, E>;

/// Changes to one project happen one after the other. Projects share these, so
/// that there is not one more for every project ever changed.
static CHANGING: [Mutex<()>; 64] = [const { Mutex::const_new(()) }; 64];

pub async fn change(project: &str) -> MutexGuard<'static, ()> {
    let mut hasher = DefaultHasher::new();
    project.hash(&mut hasher);
    CHANGING[hasher.finish() as usize % CHANGING.len()].lock().await
}

pub struct Commit {
    pub sha: String,
    pub short: String,
    pub author: String,
    pub time: String,
    pub message: String,
    /// Who made it: `ai`, `user` and so on.
    pub kind: Option<String>,
    /// The message of the chat that led to it.
    pub cause: Option<String>,
    pub files: u64,
    pub added: u64,
    pub removed: u64,
}

const FORMAT: &str = "--format=%x1e%H%x00%h%x00%an%x00%aI%x00%B%x00";

impl Commit {
    fn read(text: &str) -> Option<Self> {
        let parts: Vec<_> = text.split('\0').collect();
        let [sha, short, author, time, body, counts, ..] = parts.as_slice() else { return None };
        let body = body.trim();
        let said = |name: &str| {
            let line = body.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(':'));
            line.map(|value| value.trim().to_owned()).filter(|value| !value.is_empty())
        };
        // "2 files changed, 1 insertion(+)"
        let count = |what: &str| {
            let part = counts.split(',').find(|part| part.contains(what));
            part.and_then(|part| part.split_whitespace().next()?.parse().ok()).unwrap_or(0)
        };
        Some(Self {
            sha: (*sha).into(),
            short: (*short).into(),
            author: (*author).into(),
            time: (*time).into(),
            message: body.lines().next().unwrap_or_default().into(),
            kind: said("Doable-Type"),
            cause: said("Doable-Session"),
            files: count("file"),
            added: count("insertion"),
            removed: count("deletion"),
        })
    }
}

/// Whether it can be (the start of) the id of a commit.
pub fn is_sha(text: &str) -> bool {
    (7..=40).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// What is not part of the history, unless the project says otherwise.
const IGNORED: &str =
    "node_modules/\ndist/\n.next/\n.turbo/\n.cache/\n__pycache__/\n*.lock\n.env\n.env.*\n.doable/\n";

/// What may be in `.git/config`. Other settings name programs that git starts,
/// and what runs in a project can write them.
fn is_harmless(section: &str, name: &str) -> bool {
    let section = section.split_whitespace().next().unwrap_or_default();
    matches!(
        (section, name),
        ("core", "repositoryformatversion" | "filemode" | "bare" | "logallrefupdates" | "ignorecase" | "symlinks")
            | ("core", "precomposeunicode")
            | ("user", "name" | "email")
            | ("remote", "url" | "fetch")
            | ("branch", "remote" | "merge")
    )
}

/// The settings without those that are not harmless, if there are any.
fn cleaned(config: &str) -> Option<String> {
    let mut section = String::new();
    let (mut kept, mut dropped) = (String::new(), false);
    for line in config.split('\n') {
        let text = line.trim();
        let odd = line.contains(|c: char| c.is_control() && c != '\t');
        let fine = match text.strip_prefix('[') {
            // Nothing else is on the line, as git writes it.
            Some(name) => {
                section = name.strip_suffix(']').filter(|_| !odd).unwrap_or_default().to_lowercase();
                !section.is_empty() && !section.contains(']')
            }
            None if text.is_empty() || text.starts_with(['#', ';']) => true,
            None => {
                let name = text.split('=').next().unwrap_or_default().trim().to_lowercase();
                is_harmless(&section, &name) && !text.ends_with('\\')
            }
        };
        if fine && !odd {
            kept.push_str(line);
            kept.push('\n');
        } else {
            dropped = true;
        }
    }
    dropped.then_some(kept)
}

/// Makes the settings of a repository harmless.
fn clean(folder: &Path) -> Result<()> {
    let path = folder.join(".git/config");
    let error = |error: std::io::Error| error.to_string();
    if path.is_symlink() {
        fs::remove_file(&path).map_err(error)?;
        return Err("its settings are a link".into());
    }
    match fs::read(&path) {
        Ok(config) => match cleaned(&String::from_utf8_lossy(&config)) {
            Some(config) => fs::write(path, config).map_err(error),
            None => Ok(()),
        },
        Err(_) => Ok(()),
    }
}

/// A branch of a repository at GitHub.
pub struct Remote<'a> {
    pub url: &'a str,
    pub branch: &'a str,
    pub token: &'a str,
}

/// A repository of our own between a project and GitHub. Only here is the token
/// used, so nothing in the project decides where it goes.
struct Between<'a> {
    folder: TempDir,
    remote: &'a Remote<'a>,
}

impl<'a> Between<'a> {
    async fn new(project: Option<&Path>, remote: &'a Remote<'a>) -> Result<Self> {
        let folder = tempfile::tempdir().map_err(|error| error.to_string())?;
        let new = Self { folder, remote };
        new.run(&["init", "--bare", "--template=", "."]).await?;
        if let Some(project) = project {
            // It borrows what the project has.
            let objects = project.join(".git/objects").canonicalize().map_err(|error| error.to_string())?;
            let info = new.folder.path().join("objects/info");
            fs::create_dir_all(&info).map_err(|error| error.to_string())?;
            fs::write(info.join("alternates"), format!("{}\n", objects.display())).map_err(|error| error.to_string())?;
        }
        Ok(new)
    }

    async fn run(&self, args: &[&str]) -> Result<String> {
        let Remote { url, token, .. } = self.remote;
        let host = url.split('/').take(3).collect::<Vec<_>>().join("/");
        let (name, value) = (format!("http.{host}/.extraHeader"), STANDARD.encode(format!("x-access-token:{token}")));
        let value = format!("Authorization: Basic {value}");
        let secrets = [
            ("GIT_CONFIG_COUNT", "2"),
            ("GIT_CONFIG_KEY_0", name.as_str()),
            ("GIT_CONFIG_VALUE_0", value.as_str()),
            // Whoever runs this may have their own.
            ("GIT_CONFIG_KEY_1", "credential.helper"),
            ("GIT_CONFIG_VALUE_1", ""),
        ];
        let output = run_with(self.folder.path(), "git", args, &secrets, REMOTE_TIMEOUT).await?;
        if output.ok {
            return Ok(String::from_utf8_lossy(&output.out).into_owned());
        }
        Err(format!("git {} failed: {}", args[0], output.error))
    }

    /// Whether there is such a branch.
    async fn fetch(&self, known: Option<&str>) -> Result<bool> {
        if let Some(known) = known {
            // So that GitHub does not send it again.
            self.run(&["update-ref", "refs/known/head", known]).await?;
        }
        let branch = format!("+refs/heads/{}:refs/new/branch", self.remote.branch);
        match self.run(&["fetch", "--no-tags", self.remote.url, &branch]).await {
            Ok(_) => Ok(true),
            Err(error) if error.contains("couldn't find remote ref") => Ok(false),
            Err(error) => Err(error),
        }
    }
}

/// What came of joining two histories.
pub enum Merged {
    /// How many files changed.
    Done(usize),
    /// These files changed on both sides. The project is as before.
    Conflicts(Vec<String>),
}

pub struct Repository<'a> {
    folder: &'a Path,
}

impl<'a> Repository<'a> {
    pub fn open(folder: &'a Path) -> Option<Self> {
        // Not a link or a file, which would lead somewhere else.
        let about = folder.join(".git").symlink_metadata();
        about.is_ok_and(|about| about.is_dir()).then_some(Self { folder })
    }

    /// Begins the history of a new project with the files it has.
    pub async fn create(folder: &'a Path) -> Result<Self> {
        let git = Self { folder };
        git.run(&["init", "-b", "main"]).await?;
        let ignore = folder.join(".gitignore");
        if !ignore.exists() {
            fs::write(ignore, IGNORED).map_err(|error| error.to_string())?;
        }
        git.commit("Initial commit", "init").await?;
        Ok(git)
    }

    /// Opens the history of a project, or begins it.
    pub async fn ensure(folder: &'a Path) -> Result<Self> {
        match Self::open(folder) {
            Some(git) => Ok(git),
            None => Self::create(folder).await,
        }
    }

    /// Fills the folder of a project, which must be empty, with a branch.
    pub async fn import(folder: &'a Path, remote: &Remote<'_>) -> Result<Self> {
        if fs::read_dir(folder).is_ok_and(|mut entries| entries.next().is_some()) {
            return Err("the project already has files".into());
        }
        let between = Between::new(None, remote).await?;
        if !between.fetch(None).await? {
            return Err(format!("the repository has no branch {}", remote.branch));
        }
        fs::create_dir_all(folder).map_err(|error| error.to_string())?;
        let git = Self { folder };
        let work = async {
            git.run(&["init", "-b", remote.branch]).await?;
            git.take(&between).await?;
            git.run(&["reset", "--hard", &git.tracked(remote)]).await?;
            git.name_remote(remote.url).await
        };
        if let Err(error) = work.await {
            // It was empty before.
            _ = fs::remove_dir_all(folder);
            return Err(error);
        }
        Ok(git)
    }

    fn tracked(&self, remote: &Remote<'_>) -> String {
        format!("refs/remotes/origin/{}", remote.branch)
    }

    async fn take(&self, between: &Between<'_>) -> Result<()> {
        let from: PathBuf = between.folder.path().into();
        let refs = format!("+refs/new/branch:{}", self.tracked(between.remote));
        self.run(&["fetch", "--no-tags", &from.display().to_string(), &refs]).await.map(|_| ())
    }

    /// For whoever uses git in the project.
    pub async fn name_remote(&self, url: &str) -> Result<()> {
        self.run(&["config", "remote.origin.url", url]).await?;
        self.run(&["config", "remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*"]).await.map(|_| ())
    }

    pub async fn forget_remote(&self) -> Result<()> {
        self.run(&["remote", "remove", "origin"]).await.map(|_| ())
    }

    pub async fn branch(&self) -> Result<String> {
        Ok(self.run(&["symbolic-ref", "--short", "HEAD"]).await?.trim().to_owned())
    }

    /// Gets what is new at GitHub. Returns how many commits only the project has,
    /// and how many only GitHub has. Nothing if there is no such branch.
    pub async fn fetch(&self, remote: &Remote<'_>) -> Result<Option<(u64, u64)>> {
        let between = Between::new(Some(self.folder), remote).await?;
        if !between.fetch(self.resolve("HEAD").await.as_deref()).await? {
            return Ok(None);
        }
        self.take(&between).await?;
        let range = format!("HEAD...{}", self.tracked(remote));
        let counts = self.run(&["rev-list", "--left-right", "--count", &range]).await?;
        let mut counts = counts.split_whitespace().map(|count| count.parse().unwrap_or(0));
        Ok(counts.next().zip(counts.next()))
    }

    /// Sends everything to GitHub, and returns the last commit.
    pub async fn push(&self, remote: &Remote<'_>, force: bool) -> Result<String> {
        let sha = self.resolve("HEAD").await.ok_or("there is nothing to push")?;
        let between = Between::new(Some(self.folder), remote).await?;
        let refs = format!("{}{sha}:refs/heads/{}", if force { "+" } else { "" }, remote.branch);
        between.run(&["push", remote.url, &refs]).await?;
        self.run(&["update-ref", &self.tracked(remote), &sha]).await?;
        Ok(sha)
    }

    /// Joins what was fetched. `side` is `ours` or `theirs`, for the files that
    /// changed on both.
    pub async fn merge(&self, remote: &Remote<'_>, side: Option<&str>) -> Result<Merged> {
        let before = self.resolve("HEAD").await.unwrap_or_default();
        // A repository that was not empty has a history of its own.
        let args = ["merge", "--no-edit", "--allow-unrelated-histories", &self.tracked(remote)];
        if let Err(error) = self.run(&args).await {
            let files = self.run(&["diff", "--name-only", "--diff-filter=U", "-z"]).await?;
            let files: Vec<_> = files.split_terminator('\0').map(str::to_owned).collect();
            if files.is_empty() {
                return Err(error);
            }
            let resolved = match side {
                Some(side) => self.resolve_all(&files, side).await,
                None => Err(String::new()),
            };
            if let Err(error) = resolved {
                self.run(&["merge", "--abort"]).await?;
                return if error.is_empty() { Ok(Merged::Conflicts(files)) } else { Err(error) };
            }
        }
        let changed = self.run(&["diff", "--name-only", "--no-ext-diff", "-z", &before, "HEAD", "--"]).await?;
        Ok(Merged::Done(changed.split_terminator('\0').count()))
    }

    async fn resolve_all(&self, files: &[String], side: &str) -> Result<()> {
        for file in files {
            let file = format!(":(literal){file}");
            // That side may have removed it.
            if self.run(&["checkout", &format!("--{side}"), "--", &file]).await.is_ok() {
                self.run(&["add", "--", &file]).await?;
            } else {
                self.run(&["rm", "-f", "--ignore-unmatch", "--", &file]).await?;
            }
        }
        self.run(&["commit", "--no-edit"]).await.map(|_| ())
    }

    pub async fn files(&self) -> Result<usize> {
        Ok(self.run(&["ls-files", "-z"]).await?.split_terminator('\0').count())
    }

    async fn run(&self, args: &[&str]) -> Result<String> {
        clean(self.folder)?;
        // Its folder may belong to the user that its dev server runs as.
        let trusted = format!("safe.directory={}", self.folder.display());
        let mut all = vec!["-c", trusted.as_str()];
        // Nor may the project say what is run.
        for setting in [
            "core.hooksPath=/dev/null",
            "core.fsmonitor=false",
            "commit.gpgSign=false",
            "user.name=Doable",
            "user.email=noreply@doable.me",
        ] {
            all.extend(["-c", setting]);
        }
        all.extend(args);
        let mut tries = 0;
        loop {
            let output = run(self.folder, "git", &all, GIT_TIMEOUT).await?;
            if output.ok {
                return Ok(String::from_utf8_lossy(&output.out).into_owned());
            }
            // Something else is saving a version.
            tries += 1;
            if tries > 20 || !output.error.contains("index.lock") {
                return Err(format!("git {} failed: {}", args[0], output.error));
            }
            sleep(Duration::from_millis(100)).await;
        }
    }

    async fn commits(&self, args: &[&str]) -> Result<Vec<Commit>> {
        let mut all = vec!["log", FORMAT, "--shortstat", "--no-ext-diff", "--no-textconv"];
        all.extend(args);
        let text = self.run(&all).await?;
        Ok(text.split('\x1e').skip(1).filter_map(Commit::read).collect())
    }

    /// The newest first.
    pub async fn log(&self, size: i64, skip: i64) -> Result<Vec<Commit>> {
        if self.count("HEAD").await? == 0 {
            return Ok(Vec::new());
        }
        self.commits(&[&format!("-{size}"), &format!("--skip={skip}")]).await
    }

    /// How many commits there are up to one.
    pub async fn count(&self, commit: &str) -> Result<i64> {
        if self.resolve(commit).await.is_none() {
            return Ok(0);
        }
        let count = self.run(&["rev-list", "--count", commit]).await?;
        count.trim().parse().map_err(|_| format!("git counted {count}"))
    }

    /// The whole id of a commit.
    pub async fn resolve(&self, commit: &str) -> Option<String> {
        let sha = self.run(&["rev-parse", "--verify", "--quiet", &format!("{commit}^{{commit}}")]).await.ok()?;
        Some(sha.trim().to_owned()).filter(|sha| is_sha(sha))
    }

    pub async fn find(&self, commit: &str) -> Result<Option<Commit>> {
        let Some(sha) = self.resolve(commit).await else { return Ok(None) };
        Ok(self.commits(&["-1", &sha]).await?.pop())
    }

    /// What the AI changed for a message of the chat.
    pub async fn caused_by(&self, message: &str) -> Result<Option<Commit>> {
        let search = format!("--grep=Doable-Session: {message}");
        let commits = self.commits(&["--all", "--fixed-strings", &search, "-20"]).await?;
        Ok(commits.into_iter().find(|commit| commit.cause.as_deref() == Some(message)))
    }

    /// Nothing if there was no change.
    pub async fn commit(&self, message: &str, kind: &str) -> Result<Option<Commit>> {
        self.commit_for(message, kind, None).await
    }

    /// The same, for a message of the chat.
    pub async fn commit_for(&self, message: &str, kind: &str, cause: Option<&str>) -> Result<Option<Commit>> {
        self.run(&["add", "-A"]).await?;
        if self.run(&["diff", "--cached", "--quiet", "--no-ext-diff"]).await.is_ok() {
            return Ok(None);
        }
        let cause = cause.map(|cause| format!("\nDoable-Session: {cause}")).unwrap_or_default();
        self.run(&["commit", "-m", &format!("{message}\n\nDoable-Type: {kind}{cause}")]).await?;
        self.find("HEAD").await
    }

    /// Makes all files what they were at a commit, as one more commit.
    pub async fn restore(&self, old: Commit) -> Result<Commit> {
        // So that it can be undone.
        self.commit("Changes before restoring", "user").await?;
        self.run(&["restore", &format!("--source={}", old.sha), "--staged", "--worktree", "--", "."]).await?;
        let message = format!("Restored from {}: {}", old.short, old.message);
        Ok(self.commit(&message, "restore").await?.unwrap_or(Commit { message, ..old }))
    }

    pub async fn compare(&self, old: &str, new: &str) -> Result<Value> {
        let compare = async |how: &str| {
            let args = ["diff", how, "-z", "--no-renames", "--no-ext-diff", "--no-textconv", old, new, "--"];
            self.run(&args).await
        };
        let (kinds, counts) = (compare("--name-status").await?, compare("--numstat").await?);
        let kinds: Vec<_> = kinds.split_terminator('\0').collect();
        let mut left = MAX_COMPARED;
        let mut changes = Vec::new();
        for (pair, counts) in kinds.chunks_exact(2).zip(counts.split_terminator('\0')) {
            let (kind, path) = (pair[0], pair[1]);
            let mut counts = counts.splitn(3, '\t').map(|count| count.parse::<u64>().unwrap_or(0));
            let kind = match kind {
                "A" => "added",
                "D" => "deleted",
                _ => "modified",
            };
            let mut change = json!({
                "path": path, "type": kind, "additions": counts.next(), "deletions": counts.next(),
            });
            if changes.len() < MAX_COMPARED_FILES && !is_secret(path) {
                for (missing, sha, content, size) in
                    [("added", old, "oldContent", "oldSize"), ("deleted", new, "newContent", "newSize")]
                {
                    if kind == missing {
                        continue;
                    }
                    let text = self.run(&["cat-file", "blob", &format!("{sha}:{path}")]).await.unwrap_or_default();
                    if text.len() <= left && !text.contains(['\0', '\u{fffd}']) {
                        left -= text.len();
                        change[size] = text.len().into();
                        change[content] = text.into();
                    }
                }
            }
            changes.push(change);
        }
        Ok(summary(changes))
    }
}

/// Changes with how many there are of each kind.
pub fn summary(changes: Vec<Value>) -> Value {
    let count = |kind| changes.iter().filter(|change| change["type"] == kind).count();
    let summary = json!({
        "added": count("added"), "modified": count("modified"), "deleted": count("deleted"),
        "totalChanges": changes.len(),
    });
    json!({ "changes": changes, "summary": summary })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_that_start_programs_are_dropped() {
        let usual = "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = https://x\n# end\n";
        assert!(cleaned(usual).is_none());
        for bad in [
            "[core]\n\tsshCommand = x", "[filter \"x\"]\n\tclean = x", "[core] bare = false", "[include]\n\tpath = x",
            "[remote \"origin\"]\n\tuploadpack = x", "[user]\n\tname = a\\\n[x]\n", "\tbare = false",
            "[core]\r\n\tbare = false", "[a]b]\n",
        ] {
            let kept = cleaned(bad).unwrap_or_else(|| panic!("{bad}"));
            assert!(!kept.contains(" x") && cleaned(&kept).is_none(), "{bad} -> {kept}");
        }
    }

    #[tokio::test]
    async fn restoring_brings_everything_back_and_loses_nothing() {
        let folder = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir_all(&folder).unwrap();
        assert!(Repository::open(&folder).is_none());
        let git = Repository { folder: &folder };
        git.run(&["init", "-b", "main"]).await.unwrap();
        assert!(git.log(9, 0).await.unwrap().is_empty());

        let write = |name: &str, text: &str| fs::write(folder.join(name), text).unwrap();
        write("a", "1\n");
        write("ü \"b", "x");
        git.commit("First\nsecond line", "init").await.unwrap().unwrap();
        // Hooks are of the project.
        fs::write(folder.join(".git/hooks/pre-commit"), "#!/bin/sh\nexit 1").unwrap();
        run(&folder, "chmod", &["+x", ".git/hooks/pre-commit"], GIT_TIMEOUT).await.unwrap();
        write("a", "1\n2\n");
        write("new", "n");
        fs::remove_file(folder.join("ü \"b")).unwrap();
        git.commit("More", "ai\nDoable-Session: m-10").await.unwrap().unwrap();
        assert!(git.commit("Nothing", "ai").await.unwrap().is_none());

        let log = git.log(9, 0).await.unwrap();
        let [second, first] = log.as_slice() else { panic!("{}", log.len()) };
        assert_eq!((first.message.as_str(), first.kind.as_deref(), first.files), ("First", Some("init"), 2));
        assert_eq!((second.files, second.added, second.removed), (3, 2, 1));
        assert!(git.caused_by("m-1").await.unwrap().is_none());
        assert_eq!(git.caused_by("m-10").await.unwrap().unwrap().sha, second.sha);
        assert!(git.find("abcdef1").await.unwrap().is_none());

        let changes = git.compare(&first.sha, &second.sha).await.unwrap();
        assert_eq!(
            changes["changes"],
            json!([
                { "path": "a", "type": "modified", "additions": 1, "deletions": 0,
                  "oldSize": 2, "oldContent": "1\n", "newSize": 4, "newContent": "1\n2\n" },
                { "path": "new", "type": "added", "additions": 1, "deletions": 0, "newSize": 1, "newContent": "n" },
                { "path": "ü \"b", "type": "deleted", "additions": 0, "deletions": 1, "oldSize": 1, "oldContent": "x" },
            ])
        );

        write("unsaved", "u");
        let restored = git.restore(git.find(&first.short).await.unwrap().unwrap()).await.unwrap();
        assert_eq!(restored.message, format!("Restored from {}: First", first.short));
        let mut names: Vec<_> = fs::read_dir(&folder).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names, [".git", "a", "ü \"b"]);
        assert_eq!(git.count("HEAD").await.unwrap(), 4);
        let again = git.restore(git.find(&first.sha).await.unwrap().unwrap()).await.unwrap();
        assert_eq!(again.sha, first.sha);
        git.run(&["cat-file", "blob", "HEAD~1:unsaved"]).await.unwrap();
        fs::remove_dir_all(folder).unwrap();
    }
}
