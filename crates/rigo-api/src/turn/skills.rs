//! Skills that the AI may use, as folders on disk, where its runtime finds
//! them: those of Doable, those that whoever runs it adds to
//! `DATA_DIR/skills/own`, and those of the workspace, the project and the user.

use std::{
    collections::HashSet,
    fs::{self, File},
    io,
    path::{Component, Path, PathBuf},
    time::SystemTime,
};

use aws_lc_rs::digest::{SHA256, digest};
use serde_json::Value;
use tokio::task::spawn_blocking;
use uuid::Uuid;

use crate::{App, files, http::Failure, limits::SKILLS_AGE, params};

macro_rules! ours {
    ($($name:literal)*) => {
        &[$(($name, include_str!(concat!("../../skills/", $name)))),*]
    };
}

const OURS: &[(&str, &str)] = ours!(
    "ai-testing/SKILL.md"
    "business-card-maker/SKILL.md"
    "competitor-analysis/SKILL.md"
    "ecommerce-website/SKILL.md"
    "event-invite-maker/SKILL.md"
    "greeting-card/SKILL.md"
    "inbuilt-database/SKILL.md"
    "magazine-flipbook/SKILL.md"
    "newsletter-template/SKILL.md"
    "remotion-video-creation/SKILL.md"
    "remotion-video-creation/references/advanced-integrations.md"
    "remotion-video-creation/references/data-and-social.md"
    "remotion-video-creation/references/programmatic-video.md"
    "remotion-video-creation/references/rendering-deployment.md"
    "remotion-video-creation/references/video-types.md"
    "resume-cv/SKILL.md"
);

/// The name of a skill as a folder.
fn slug(name: &str) -> String {
    let name: String = name.to_lowercase().chars().map(|one| if one.is_ascii_alphanumeric() { one } else { '-' }).collect();
    let name: Vec<_> = name.split('-').filter(|part| !part.is_empty()).collect();
    let name: String = name.join("-").chars().take(64).collect();
    if name.is_empty() { "skill".into() } else { name }
}

fn has_header(text: &str) -> bool {
    let mut lines = text.lines();
    lines.next().is_some_and(|line| line.trim_end() == "---") && lines.any(|line| line.trim_end() == "---")
}

/// The runtime takes only skills that say what they are for.
fn with_header(text: &str, name: &str, about: &str) -> String {
    if has_header(text) {
        return text.to_owned();
    }
    // JSON texts are YAML texts too.
    format!("---\nname: {}\ndescription: {}\n---\n\n{text}", Value::from(name), Value::from(about.replace('\n', " ")))
}

fn save(folder: &Path, name: &str, text: &str) -> io::Result<()> {
    files::write(folder, name, text).map_err(io::Error::other)
}

fn is_safe(name: &str) -> bool {
    let is_name = |part: Component<'_>| matches!(part, Component::Normal(part) if part.len() <= 255);
    name.len() <= 512 && Path::new(name).components().all(is_name)
}

/// A folder with what is in `parts` that nothing changes any more. It has the
/// hash of its content as its name.
fn set(root: &Path, parts: &[(String, String)]) -> io::Result<PathBuf> {
    let mut all = Vec::new();
    for (name, text) in parts {
        all.extend_from_slice(&(name.len() as u64).to_le_bytes());
        all.extend_from_slice(name.as_bytes());
        all.extend_from_slice(&(text.len() as u64).to_le_bytes());
        all.extend_from_slice(text.as_bytes());
    }
    let folder = root.join(hex::encode(digest(&SHA256, &all)));
    if let Ok(known) = File::open(&folder) {
        known.set_modified(SystemTime::now())?;
        return Ok(folder);
    }
    fs::create_dir_all(root)?;
    let is_old = |entry: &fs::DirEntry| {
        let changed = entry.metadata().and_then(|about| about.modified()).ok();
        changed.and_then(|changed| changed.elapsed().ok()).is_some_and(|age| age > SKILLS_AGE)
    };
    for old in fs::read_dir(root)?.flatten().filter(is_old) {
        let _ = fs::remove_dir_all(old.path());
    }
    let new = tempfile::Builder::new().prefix("new-").tempdir_in(root)?;
    for (name, text) in parts {
        save(new.path(), name, text)?;
    }
    match fs::rename(new.path(), &folder) {
        // Another turn was faster.
        Err(_) if folder.exists() => {}
        done => done?,
    }
    Ok(folder)
}

/// The folders in one that are skills. A Markdown file becomes one.
fn own(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(root).into_iter().flatten().flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else { continue };
        let markdown = name.strip_suffix(".md").filter(|name| !name.eq_ignore_ascii_case("readme"));
        if path.join("SKILL.md").is_file() {
            found.push(path);
        } else if let Some(name) = markdown.filter(|_| path.is_file()) {
            let folder = root.join(slug(name));
            if folder.exists() {
                continue;
            }
            let text = fs::read_to_string(&path)?;
            let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with("```"));
            let title = lines.next().map(|line| line.trim_start_matches('#').trim()).unwrap_or(name);
            let about: String = lines.find(|line| !line.starts_with('#')).unwrap_or_default().chars().take(280).collect();
            save(root, &format!("{}/SKILL.md", slug(name)), &with_header(&text, name, &format!("{title}. {about}")))?;
            fs::remove_file(&path)?;
            found.push(folder);
        }
    }
    found.sort();
    Ok(found)
}

/// The skills of the workspace, of the project and of the user that a turn can
/// use, and the folders in which all are.
pub struct Skills {
    names: HashSet<String>,
    pub folders: Vec<PathBuf>,
}

impl Skills {
    pub async fn find(app: &App, workspace: &str, project: Uuid, user: Uuid) -> Result<Self, Failure> {
        const SKILLS: &str = "
            SELECT id, scope, skill_name AS name, skill_content AS text, description AS about,
              ARRAY(SELECT jsonb_build_array(file_path, content) FROM context_skill_files f
                WHERE f.skill_id = s.id ORDER BY file_path) AS files
            FROM context_skills s
            WHERE workspace_id = $1 AND (scope = 'workspace' OR (scope = 'project' AND project_id = $2)
              OR (scope = 'user' AND user_id = $3))
            ORDER BY scope, skill_name, id";
        let rows = app.db.all(SKILLS, params![workspace, project, user]).await?;
        let mut names: HashSet<_> = OURS.iter().filter_map(|(name, _)| Some(name.split_once('/')?.0.to_owned())).collect();
        let mut parts = Vec::new();
        let mut used = HashSet::new();
        for row in &rows {
            let text = |field: &str| row[field].as_str().unwrap_or_default();
            let name = slug(text("name"));
            let mut folder = format!("{}/{name}", text("scope"));
            if !used.insert(folder.clone()) {
                folder = format!("{folder}-{}", used.len());
            }
            names.insert(name);
            parts.push((format!("{folder}/SKILL.md"), with_header(text("text"), text("name"), text("about"))));
            for file in row["files"].as_array().into_iter().flatten() {
                let (Some(name), Some(text)) = (file[0].as_str(), file[1].as_str()) else { continue };
                let name = format!("{folder}/{name}");
                // One name must not be a folder of another.
                let fits = |(other, _): &(String, String)| {
                    !Path::new(other).starts_with(&name) && !Path::new(&name).starts_with(other)
                };
                if is_safe(&name) && parts.iter().all(fits) {
                    parts.push((name, text.to_owned()));
                }
            }
        }
        let root = app.skills.clone();
        let folders = spawn_blocking(move || {
            let sets = root.join("sets");
            let mut folders = Vec::new();
            let mut add = |set: &Path, names: &mut dyn Iterator<Item = &str>| {
                let mut seen = HashSet::new();
                folders.extend(names.filter(|name| seen.insert(name.to_string())).map(|name| set.join(name)));
            };
            let ours: Vec<_> = OURS.iter().map(|(name, text)| ((*name).to_owned(), (*text).to_owned())).collect();
            add(&set(&sets, &ours)?, &mut OURS.iter().filter_map(|(name, _)| Some(name.split_once('/')?.0)));
            if !parts.is_empty() {
                add(&set(&sets, &parts)?, &mut parts.iter().filter_map(|(name, _)| Some(name.split_once('/')?.0)));
            }
            folders.extend(own(&root.join("own"))?);
            io::Result::Ok(folders)
        });
        let folders = folders.await??;
        names.extend(folders.iter().filter_map(|path| Some(path.file_name()?.to_str()?.to_owned())));
        Ok(Self { names, folders })
    }

    /// A message can begin with `/name` to have the AI use a skill.
    pub fn asked(&self, message: &str) -> Option<String> {
        let rest = message.strip_prefix('/')?;
        let end = rest.find(|one: char| !(one.is_ascii_alphanumeric() || "_-".contains(one))).unwrap_or(rest.len());
        let (name, rest) = rest.split_at(end);
        let known = self.names.contains(&slug(name)) && !name.is_empty() && !rest.starts_with(['/', '.']);
        known.then(|| format!("Use the skill \"{name}\" for this.\n\n{}", rest.trim_start()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_set_is_written_once_and_old_ones_go() {
        let root = tempfile::tempdir().unwrap();
        let parts = |text: &str| vec![("a/SKILL.md".to_owned(), text.to_owned()), ("a/b/c.md".to_owned(), "c".to_owned())];
        let first = set(root.path(), &parts("1")).unwrap();
        assert_eq!(fs::read_to_string(first.join("a/b/c.md")).unwrap(), "c");
        assert_eq!(set(root.path(), &parts("1")).unwrap(), first);
        let old = SystemTime::now() - SKILLS_AGE * 2;
        File::open(&first).unwrap().set_modified(old).unwrap();
        let second = set(root.path(), &parts("2")).unwrap();
        assert!(second.exists() && !first.exists());
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_file_becomes_a_skill() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("Card Maker.md"), "# Cards\n\nMakes \"cards\".\n").unwrap();
        fs::write(root.path().join("README.md"), "no").unwrap();
        let folder = root.path().join("card-maker");
        assert_eq!(own(root.path()).unwrap(), [folder.as_path()]);
        let text = fs::read_to_string(folder.join("SKILL.md")).unwrap();
        assert!(text.starts_with("---\nname: \"Card Maker\"\ndescription: \"Cards. Makes \\\"cards\\\".\"\n---\n\n# Cards"), "{text}");
        assert_eq!(own(root.path()).unwrap().len(), 1);
        assert_eq!(own(&root.path().join("none")).unwrap().len(), 0);
        assert!(OURS.iter().filter(|(name, _)| name.ends_with("/SKILL.md")).all(|(_, text)| has_header(text)));
    }

    #[test]
    fn a_message_can_name_a_skill() {
        let skills = Skills { names: ["resume-cv".into()].into(), folders: Vec::new() };
        assert_eq!(skills.asked("/resume-cv for Ani").unwrap(), "Use the skill \"resume-cv\" for this.\n\nfor Ani");
        assert_eq!(skills.asked("/etc/passwd is wrong"), None);
        assert_eq!(skills.asked("/resume-cv/a.txt"), None);
        assert_eq!(skills.asked("resume-cv"), None);
    }
}
