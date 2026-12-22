//! The files of projects.

use std::{
    fs,
    path::{Component, Path, PathBuf},
    vec::IntoIter,
};

pub struct File {
    /// Within the project.
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
}

/// The files in a folder and those in it, in order. Links are left out, so
/// nothing outside is found. This waits for the disk.
pub struct Files {
    root: PathBuf,
    folders: Vec<IntoIter<fs::DirEntry>>,
    skip: fn(&str) -> bool,
}

impl Files {
    /// `skip` says which folders are left out.
    pub fn of(root: &Path, skip: fn(&str) -> bool) -> Self {
        Self { root: root.to_owned(), folders: vec![open(root)], skip }
    }
}

fn open(folder: &Path) -> IntoIter<fs::DirEntry> {
    let mut entries: Vec<_> = fs::read_dir(folder).into_iter().flatten().flatten().collect();
    entries.sort_by_key(fs::DirEntry::file_name);
    entries.into_iter()
}

impl Iterator for Files {
    type Item = File;

    fn next(&mut self) -> Option<File> {
        loop {
            let Some(entry) = self.folders.last_mut()?.next() else {
                self.folders.pop();
                continue;
            };
            let (path, name) = (entry.path(), entry.file_name());
            let (Some(name), Ok(kind)) = (name.to_str(), entry.file_type()) else { continue };
            if kind.is_dir() && !(self.skip)(name) {
                self.folders.push(open(&path));
            } else if kind.is_file()
                && let (Ok(about), Some(name)) = (entry.metadata(), path.strip_prefix(&self.root).ok().and_then(Path::to_str))
            {
                return Some(File { name: name.into(), size: about.len(), path });
            }
        }
    }
}

/// Nothing if it is not text that Postgres can keep.
pub fn read(path: &Path) -> Option<String> {
    fs::read(path).ok().and_then(|bytes| String::from_utf8(bytes).ok()).filter(|text| !text.contains('\0'))
}

/// Where the values of secrets are.
pub fn is_secret(name: &str) -> bool {
    let name = name.rsplit('/').next().unwrap_or(name);
    name.starts_with(".env") && !name.ends_with(".example")
}

/// Where a file really is, if that is in the project.
pub fn inside(root: &Path, name: &str) -> Option<PathBuf> {
    let (root, path) = (root.canonicalize().ok()?, root.join(name).canonicalize().ok()?);
    path.starts_with(root).then_some(path)
}

/// Writes a file, unless its name or a link leads out of the project.
pub fn write(root: &Path, name: &str, content: impl AsRef<[u8]>) -> Result<(), String> {
    let inside = !name.is_empty() && Path::new(name).components().all(|part| matches!(part, Component::Normal(_)));
    let path = root.join(name);
    let folder = path.parent().filter(|_| inside).ok_or("not a name in the project")?;
    let error = |error: std::io::Error| error.to_string();
    let root = root.canonicalize().map_err(error)?;
    // The nearest folder there is, before anything is made in it.
    let near = folder.ancestors().find(|folder| folder.symlink_metadata().is_ok()).ok_or("no such project")?;
    if !near.canonicalize().map_err(error)?.starts_with(root) || path.is_symlink() {
        return Err("a link is in the way".into());
    }
    fs::create_dir_all(folder).map_err(error)?;
    fs::write(&path, content).map_err(error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn nothing_outside_is_read_or_written() {
        let top = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let root = top.join("project");
        fs::create_dir_all(top.join("other")).unwrap();
        fs::create_dir_all(&root).unwrap();
        write(&root, "b/c/d.txt", "d").unwrap();
        write(&root, "b.txt", "b").unwrap();
        write(&root, "a/skipped/x.txt", "x").unwrap();
        symlink(top.join("other"), root.join("out")).unwrap();
        symlink(top.join("other/new"), root.join("new")).unwrap();
        for name in ["../x", "/x", "", "out/x", "out/deep/x", "new", "a/../../x"] {
            assert!(write(&root, name, "x").is_err(), "{name}");
        }
        assert!(inside(&root, "b.txt").is_some());
        for name in ["../project", "../other", "out", "/", "none"] {
            assert!(name == "../project" || inside(&root, name).is_none(), "{name}");
        }
        assert_eq!(fs::read_dir(top.join("other")).unwrap().count(), 0);
        let names: Vec<_> = Files::of(&root, |name| name == "skipped").map(|file| file.name).collect();
        assert_eq!(names, ["b/c/d.txt", "b.txt"]);
        fs::remove_dir_all(top).unwrap();
    }

    #[test]
    fn examples_are_not_secret() {
        assert!(is_secret("a/.env") && is_secret(".env.local"));
        assert!(!is_secret(".env.example") && !is_secret("src/env.ts"));
    }
}
