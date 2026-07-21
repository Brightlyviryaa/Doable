//! Reads and writes project files, confined to one project directory.

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use crate::limits::{MAX_FILE_BYTES, MAX_PATH_BYTES};

#[derive(Clone)]
pub struct Storage {
    root: PathBuf,
}

fn denied(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}

/// The same names as FORBIDDEN_PATHS in services/api/src/ai/project-files.ts, so
/// the shared editor is not a way around the API. `.env` files hold secrets, and
/// git runs commands named in `.git`.
const FORBIDDEN: [&str; 6] = [
    ".git",
    ".env",
    ".env.local",
    ".env.production",
    "node_modules",
    "dist",
];

/// Ignores case because some file systems do.
fn is_forbidden(name: &OsStr) -> bool {
    FORBIDDEN.iter().any(|f| name.eq_ignore_ascii_case(f))
}

impl Storage {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// `None` when the file does not exist.
    pub async fn read(&self, path: &str) -> io::Result<Option<String>> {
        let (this, path) = (self.clone(), path.to_owned());
        tokio::task::spawn_blocking(move || this.read_blocking(&path)).await?
    }

    pub async fn write(&self, path: &str, content: String) -> io::Result<()> {
        let (this, path) = (self.clone(), path.to_owned());
        tokio::task::spawn_blocking(move || this.write_blocking(&path, &content)).await?
    }

    fn resolve(&self, path: &str) -> io::Result<PathBuf> {
        if path.len() > MAX_PATH_BYTES || path.contains('\0') {
            return Err(denied("invalid path"));
        }
        let mut full = self.root.clone();
        for part in Path::new(path.trim_start_matches('/')).components() {
            match part {
                Component::Normal(name) if is_forbidden(name) => {
                    return Err(denied("path is not open to editing"));
                }
                Component::Normal(name) => full.push(name),
                Component::CurDir => {}
                _ => return Err(denied("path leaves the project")),
            }
        }
        if full == self.root {
            return Err(denied("path is the project directory"));
        }
        Ok(full)
    }

    /// Generated code can plant symlinks, so check where a path really leads.
    fn check_inside(&self, existing: &Path) -> io::Result<()> {
        let real = existing.canonicalize()?;
        match real.strip_prefix(self.root.canonicalize()?) {
            Ok(inside) if inside.iter().any(is_forbidden) => {
                Err(denied("path is not open to editing"))
            }
            Ok(_) => Ok(()),
            Err(_) => Err(denied("path leaves the project through a symlink")),
        }
    }

    fn read_blocking(&self, path: &str) -> io::Result<Option<String>> {
        let full = self.resolve(path)?;
        let meta = match fs::metadata(&full) {
            Ok(meta) => meta,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        self.check_inside(&full)?;
        // Opening a FIFO or device could block forever.
        if !meta.is_file() {
            return Err(denied("not a regular file"));
        }
        let mut content = String::new();
        // `take` holds even if the file grows after the size was read.
        // Non-UTF-8 is an error: writing it back later would corrupt it.
        fs::File::open(&full)?
            .take(MAX_FILE_BYTES as u64 + 1)
            .read_to_string(&mut content)?;
        if content.len() > MAX_FILE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "file is too large to edit together",
            ));
        }
        Ok(Some(content))
    }

    fn write_blocking(&self, path: &str, content: &str) -> io::Result<()> {
        let full = self.resolve(path)?;
        fs::create_dir_all(&self.root)?;
        let parent = full.parent().unwrap_or(&self.root);
        // Check before creating directories, not after.
        if let Some(existing) = parent.ancestors().find(|p| p.exists()) {
            self.check_inside(existing)?;
        }
        fs::create_dir_all(parent)?;
        if fs::symlink_metadata(&full).is_ok_and(|m| m.is_symlink()) {
            self.check_inside(&full)?;
        }
        fs::write(&full, content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rigo-ws-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn round_trips_and_reports_missing_files() {
        let dir = temp();
        let s = Storage::new(dir.join("p"));
        assert_eq!(s.read("src/a.ts").await.unwrap(), None);
        s.write("/src/a.ts", "héllo".into()).await.unwrap();
        assert_eq!(s.read("src/a.ts").await.unwrap().as_deref(), Some("héllo"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn refuses_to_leave_the_project() {
        let dir = temp();
        fs::create_dir_all(dir.join("p")).unwrap();
        fs::write(dir.join("secret"), "s").unwrap();
        std::os::unix::fs::symlink(&dir, dir.join("p/link")).unwrap();
        std::os::unix::fs::symlink(dir.join("secret"), dir.join("p/file")).unwrap();
        let s = Storage::new(dir.join("p"));
        for path in ["../secret", "a/../../secret", "link/secret", "file", ""] {
            assert!(s.read(path).await.is_err(), "read {path}");
            assert!(s.write(path, "x".into()).await.is_err(), "write {path}");
        }
        assert!(s.write("link/new/x", "x".into()).await.is_err());
        assert!(!dir.join("new").exists());
        assert_eq!(fs::read_to_string(dir.join("secret")).unwrap(), "s");
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn refuses_secrets_and_git_internals() {
        let dir = temp();
        fs::create_dir_all(dir.join(".git/hooks")).unwrap();
        fs::write(dir.join(".git/config"), "safe").unwrap();
        std::os::unix::fs::symlink(dir.join(".git"), dir.join("link")).unwrap();
        let s = Storage::new(dir.clone());
        for path in [
            ".git/config",
            "./.GIT/config",
            "sub/.git/config",
            "link/config",
            "link/hooks/x",
        ] {
            assert!(s.write(path, "evil".into()).await.is_err(), "write {path}");
        }
        assert!(s.read(".git/config").await.is_err() && s.read("link/config").await.is_err());
        assert_eq!(fs::read_to_string(dir.join(".git/config")).unwrap(), "safe");
        fs::write(dir.join(".env"), "KEY=1").unwrap();
        std::os::unix::fs::symlink(dir.join(".env"), dir.join("notes.txt")).unwrap();
        for path in [
            ".env",
            ".ENV",
            "app/.env.local",
            "node_modules/x/index.js",
            "notes.txt",
        ] {
            assert!(s.read(path).await.is_err(), "read {path}");
            assert!(s.write(path, "x".into()).await.is_err(), "write {path}");
        }
        assert_eq!(fs::read_to_string(dir.join(".env")).unwrap(), "KEY=1");
        s.write(".gitignore", "target".into()).await.unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn refuses_large_and_binary_files() {
        let dir = temp();
        fs::write(dir.join("big"), vec![b'a'; MAX_FILE_BYTES + 1]).unwrap();
        fs::write(dir.join("bin"), [0xff, 0xfe, 0x00]).unwrap();
        let s = Storage::new(dir.clone());
        assert!(s.read("big").await.is_err());
        assert!(s.read("bin").await.is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
