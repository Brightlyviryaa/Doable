//! Copies what a build made to where it is served from. The project wrote those
//! files, so nothing outside of its folder may come along.

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::fs::symlink},
    path::{Component, Path, PathBuf},
};

use aws_lc_rs::digest::{Context, SHA256};

use crate::limits::{MAX_SITE, MAX_SITE_FILES};

pub struct Copied {
    /// Within the folder.
    pub name: String,
    pub size: u64,
    /// Of what is in it.
    pub hash: String,
}

/// What has been copied so far.
pub struct Copy {
    /// What is copied must be in here.
    project: PathBuf,
    /// Whether links within the folder are kept. Others never are.
    links: bool,
    size: u64,
    count: usize,
}

/// Whether a link stays in the folder that it is in.
fn stays(name: &Path, target: &Path) -> bool {
    let mut depth = name.components().count() as i64 - 1;
    for part in target.components() {
        depth += match part {
            Component::Normal(_) => 1,
            Component::CurDir => 0,
            Component::ParentDir => -1,
            _ => return false,
        };
        if depth < 0 {
            return false;
        }
    }
    true
}

impl Copy {
    pub fn new(project: &Path, links: bool) -> io::Result<Self> {
        Ok(Self { project: project.canonicalize()?, links, size: 0, count: 0 })
    }

    pub fn all(&mut self, from: &Path, to: &Path) -> io::Result<Vec<Copied>> {
        let root = from.canonicalize()?;
        if !root.starts_with(&self.project) {
            return Err(io::Error::other(format!("{} is not in the project", from.display())));
        }
        let mut copied = Vec::new();
        fs::create_dir_all(to)?;
        let mut folders = vec![PathBuf::new()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(root.join(&folder))? {
                let entry = entry?;
                let (name, kind) = (folder.join(entry.file_name()), entry.file_type()?);
                if kind.is_dir() {
                    fs::create_dir_all(to.join(&name))?;
                    folders.push(name);
                    continue;
                }
                self.count += 1;
                if self.count > MAX_SITE_FILES {
                    return Err(io::Error::other(format!("there are more than {MAX_SITE_FILES} files")));
                }
                if kind.is_file() {
                    copied.push(self.one(&root, &name, &to.join(&name))?);
                } else if kind.is_symlink() && self.links {
                    let target = fs::read_link(entry.path())?;
                    if stays(&name, &target) {
                        symlink(target, to.join(&name))?;
                    }
                }
            }
        }
        copied.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(copied)
    }

    fn one(&mut self, root: &Path, name: &Path, to: &Path) -> io::Result<Copied> {
        let mut from = File::open(root.join(name))?;
        // A folder may have become a link a moment ago.
        let real = fs::read_link(format!("/proc/self/fd/{}", from.as_raw_fd()));
        if real.is_ok_and(|real| !real.starts_with(root)) || !from.metadata()?.is_file() {
            return Err(io::Error::other(format!("{} is not in the project", name.display())));
        }
        let mut out = File::create(to)?;
        let (mut hash, mut size, mut part) = (Context::new(&SHA256), 0, vec![0; 64 * 1024]);
        loop {
            let count = from.read(&mut part)?;
            if count == 0 {
                break;
            }
            size += count as u64;
            self.size += count as u64;
            if self.size > MAX_SITE {
                return Err(io::Error::other(format!("it is larger than {} MB", MAX_SITE >> 20)));
            }
            hash.update(&part[..count]);
            out.write_all(&part[..count])?;
        }
        Ok(Copied { name: name.to_string_lossy().into_owned(), size, hash: hex::encode(hash.finish()) })
    }
}

/// Removes a folder, if it is there.
pub fn remove(folder: &Path) -> io::Result<()> {
    match fs::remove_dir_all(folder) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Puts a folder in the place of another one, which is removed.
pub fn replace(new: &Path, old: &Path) -> io::Result<()> {
    let gone = old.with_extension("old");
    remove(&gone)?;
    if old.exists() {
        fs::rename(old, &gone)?;
    }
    if let Err(error) = fs::rename(new, old) {
        let _ = fs::rename(&gone, old);
        return Err(error);
    }
    remove(&gone)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_from_outside_is_copied() {
        let place = tempfile::tempdir().unwrap();
        let at = |name: &str| place.path().join(name);
        fs::create_dir_all(at("dist/assets")).unwrap();
        fs::write(at("secret"), "s").unwrap();
        fs::write(at("dist/index.html"), "abc").unwrap();
        fs::write(at("dist/assets/a.js"), "").unwrap();
        for (target, name) in [("../secret", "dist/a"), ("/etc", "dist/b"), ("../index.html", "dist/assets/c"), ("../..", "dist/assets/d")] {
            symlink(target, at(name)).unwrap();
        }
        let copied = Copy::new(place.path(), false).unwrap().all(&at("dist"), &at("plain")).unwrap();
        assert_eq!(copied.iter().map(|file| &*file.name).collect::<Vec<_>>(), ["assets/a.js", "index.html"]);
        assert_eq!((copied[1].size, &copied[1].hash[..8]), (3, "ba7816bf"));
        assert_eq!(fs::read_dir(at("plain")).unwrap().count(), 2);
        let mut copy = Copy::new(&at("dist"), true).unwrap();
        copy.all(&at("dist"), &at("linked")).unwrap();
        symlink("/usr", at("dist/public")).unwrap();
        assert!(copy.all(&at("dist/public"), &at("public")).is_err());
        assert_eq!(fs::read_to_string(at("linked/assets/c")).unwrap(), "abc");
        assert!(!at("linked/a").is_symlink() && !at("linked/b").is_symlink() && !at("linked/assets/d").is_symlink());

        replace(&at("linked"), &at("plain")).unwrap();
        assert!(at("plain/assets/c").is_symlink() && !at("linked").exists() && !at("plain.old").exists());
    }
}
