//! Resolves shared secrets exactly as packages/shared/src/security/secret-resolver.ts
//! does, so this service and the API agree on them.

use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const GENERATED: [&str; 3] = ["JWT_SECRET", "ENCRYPTION_KEY", "INTERNAL_SECRET"];

type Record = BTreeMap<String, String>;

fn random() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
    Ok(hex::encode(bytes))
}

fn is_placeholder(value: &str) -> bool {
    let value = value.trim().to_ascii_lowercase();
    ["changeme", "change-me", "change_me", "change me"]
        .iter()
        .any(|p| value.starts_with(p))
}

pub fn repo_root() -> PathBuf {
    let cwd = std::env::current_dir().unwrap_or_default();
    cwd.ancestors()
        .take(16)
        .find(|dir| dir.join("pnpm-workspace.yaml").exists() || dir.join(".git").exists())
        .unwrap_or(&cwd)
        .to_path_buf()
}

pub fn resolve(name: &str, production: bool) -> Result<String, String> {
    if let Some(value) = std::env::var(name)
        .ok()
        .filter(|v| !v.is_empty() && !is_placeholder(v))
    {
        return Ok(value);
    }
    if production {
        return Err(format!(
            "{name} is missing or a placeholder. Set a strong value (e.g. `openssl rand -hex 32`)."
        ));
    }
    let files = match std::env::var("DOABLE_SECRETS_FILE") {
        Ok(file) => vec![PathBuf::from(file)],
        Err(_) => {
            let home = std::env::var("HOME").unwrap_or_default();
            vec![
                repo_root().join(".doable-data/dev-secrets.json"),
                Path::new(&home).join(".doable/dev-secrets.json"),
            ]
        }
    };
    files
        .iter()
        .find_map(|file| load_or_create(file))
        .and_then(|mut record| record.remove(name))
        .ok_or_else(|| format!("{name} is not set and no development secrets file is usable"))
}

fn load_or_create(file: &Path) -> Option<Record> {
    fs::create_dir_all(file.parent()?).ok()?;
    let mut fresh = Record::new();
    for name in GENERATED {
        fresh.insert(name.into(), random().ok()?);
    }
    // Only one process wins an exclusive create; the other reads its values.
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(file)
    {
        Ok(mut out) => {
            out.write_all(serde_json::to_string_pretty(&fresh).ok()?.as_bytes())
                .ok()?;
            tracing::warn!("no secrets in the environment; created {}", file.display());
            Some(fresh)
        }
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            let mut record: Record = serde_json::from_str(&fs::read_to_string(file).ok()?).ok()?;
            let known = record.values().filter(|v| !v.is_empty()).count();
            record.retain(|_, v| !v.is_empty());
            for (name, value) in fresh {
                record.entry(name).or_insert(value);
            }
            if record.len() > known {
                let _ = fs::write(file, serde_json::to_string_pretty(&record).ok()?);
            }
            Some(record)
        }
        Err(_) => None,
    }
}

/// Warns when other users on the machine can read `.env`.
pub fn check_env_file(path: &Path) {
    let Ok(meta) = fs::metadata(path) else { return };
    if meta.mode() & 0o044 != 0 {
        tracing::warn!(
            "{} has mode {:o} and is readable by others; chmod 600 it",
            path.display(),
            meta.mode() & 0o777
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn development_secrets_are_stable_and_private() {
        let dir = std::env::temp_dir().join(format!("rigo-secrets-{}", uuid::Uuid::new_v4()));
        let file = dir.join("dev.json");
        let first = load_or_create(&file).unwrap();
        assert_eq!(first, load_or_create(&file).unwrap());
        assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, 0o600);
        fs::write(&file, r#"{"JWT_SECRET":"kept"}"#).unwrap();
        let filled = load_or_create(&file).unwrap();
        assert_eq!(filled["JWT_SECRET"], "kept");
        assert_eq!(filled, load_or_create(&file).unwrap());
        fs::remove_dir_all(dir).unwrap();
        assert!(is_placeholder("change-me-run-openssl-rand-hex-32"));
    }
}
