//! The history of a project, which is a git repository in its folder.

use std::{
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    path::Path,
    time::Duration,
};

use serde_json::{Value, json};
use tokio::{
    sync::{Mutex, MutexGuard},
    time::sleep,
};

use crate::{
    files::is_secret,
    limits::{GIT_TIMEOUT, MAX_COMPARED, MAX_COMPARED_FILES},
    run::run,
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

pub struct Repository<'a> {
    folder: &'a Path,
}

impl<'a> Repository<'a> {
    pub fn open(folder: &'a Path) -> Option<Self> {
        folder.join(".git").exists().then_some(Self { folder })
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

    async fn run(&self, args: &[&str]) -> Result<String> {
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
            // Node commits what the AI does.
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
    async fn commit(&self, message: &str, kind: &str) -> Result<Option<Commit>> {
        self.run(&["add", "-A"]).await?;
        if self.run(&["diff", "--cached", "--quiet", "--no-ext-diff"]).await.is_ok() {
            return Ok(None);
        }
        self.run(&["commit", "-m", &format!("{message}\n\nDoable-Type: {kind}")]).await?;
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
