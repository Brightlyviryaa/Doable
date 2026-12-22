//! Projects from elsewhere often have styles for Tailwind 4 and the setup of
//! Tailwind 3, so that nothing is styled. This makes the setup fit the styles.

use std::{
    path::{Path, PathBuf},
    sync::LazyLock,
};

use regex::Regex;
use serde_json::{Value, json};
use tokio::{fs, task::spawn_blocking};

use super::{packages::{add, forget_prepared, major, read, wanted, write}, setup::put};
use crate::limits::{MAX_FILE, REPAIR_TIMEOUT};

const PLUGIN: &str = "@tailwindcss/postcss";
const VERSION: &str = "^4.0.0";

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a constant")
}

/// What only Tailwind 4 knows.
static NEW: LazyLock<Regex> = LazyLock::new(|| {
    regex(r#"@import\s+["']tailwindcss["']|@(?:theme|custom-variant|utility)\b|@(?:plugin|reference|source)\s+["']"#)
});
static OLD: LazyLock<Regex> = LazyLock::new(|| regex(r"\btailwindcss\b"));
static PREFIXER: LazyLock<Regex> = LazyLock::new(|| regex(r"\bautoprefixer\b"));
static OTHERS: LazyLock<Regex> = LazyLock::new(|| regex("postcss-|cssnano|nesting|preset-env"));
static KEY: LazyLock<Regex> = LazyLock::new(|| regex(r#"(?:"tailwindcss"|'tailwindcss'|tailwindcss)(\s*:)"#));
static LINE: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"(?m)^\s*(?:"tailwindcss"|'tailwindcss'|tailwindcss)\s*:\s*\{\s*\},?\s*$\n?"#));
static MODULE: LazyLock<Regex> = LazyLock::new(|| regex(r"export\s+default"));

fn styles(folder: &Path, depth: usize, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if found.len() >= 60 {
            return;
        }
        let Ok(kind) = entry.file_type() else { continue };
        if name == "node_modules" || name.starts_with('.') {
            continue;
        }
        if kind.is_dir() && depth < 4 {
            styles(&entry.path(), depth + 1, found);
        } else if kind.is_file() && name.ends_with(".css") && entry.metadata().is_ok_and(|file| file.len() <= MAX_FILE as u64) {
            found.push(entry.path());
        }
    }
}

fn are_new(folder: &Path) -> bool {
    let mut files = Vec::new();
    for name in ["src", "app", "styles", "."] {
        styles(&folder.join(name), 0, &mut files);
    }
    files.iter().filter_map(|file| std::fs::read_to_string(file).ok()).any(|text| NEW.is_match(&text))
}

fn whole(module: bool) -> String {
    let start = if module { "export default" } else { "module.exports =" };
    format!("{start} {{\n  plugins: {{\n    \"{PLUGIN}\": {{}},\n  }},\n}};\n")
}

fn with_plugin(config: &str) -> String {
    if config.contains(PLUGIN) {
        config.into()
    } else if OLD.is_match(config) && PREFIXER.is_match(config) && !OTHERS.is_match(config) {
        whole(MODULE.is_match(config))
    } else {
        KEY.replace(config, format!("\"{PLUGIN}\"$1")).into_owned()
    }
}

async fn first(folder: &Path, names: &[&'static str]) -> Option<(&'static str, String)> {
    for name in names {
        if let Ok(text) = fs::read_to_string(folder.join(name)).await {
            return Some((name, text));
        }
    }
    None
}

pub async fn repair(folder: &Path) -> Result<(), String> {
    let search: PathBuf = folder.into();
    if !spawn_blocking(move || are_new(&search)).await.unwrap_or(false) {
        return Ok(());
    }
    let vite = ["vite.config.ts", "vite.config.js", "vite.config.mjs"];
    let mut by_vite = false;
    for name in vite {
        by_vite |= fs::read_to_string(folder.join(name)).await.is_ok_and(|text| text.contains("@tailwindcss/vite"));
    }
    let modules = folder.join("node_modules");
    let installed = read(&modules.join("tailwindcss")).await;
    let installed = installed.and_then(|package| major(package.get("version")?.as_str()?)).is_some_and(|major| major >= 4);
    let config = first(folder, &["postcss.config.js", "postcss.config.cjs", "postcss.config.mjs", "postcss.config.ts"]).await;
    let is_set = config.as_ref().is_some_and(|(_, text)| text.contains(PLUGIN));
    let is_old = config.as_ref().is_some_and(|(_, text)| !text.contains(PLUGIN) && OLD.is_match(text));
    let plugin = modules.join(PLUGIN).exists();
    if installed && !is_old && (by_vite || plugin && is_set) {
        return Ok(());
    }
    let Some(mut package) = read(folder).await else { return Err("package.json cannot be read".into()) };
    let mut packages = Vec::new();
    if !installed || wanted(&package, "tailwindcss").and_then(major).is_some_and(|major| major < 4) {
        let is_main = package.get("dependencies").is_some_and(|known| known["tailwindcss"].is_string());
        let known = package.entry(if is_main { "dependencies" } else { "devDependencies" }).or_insert_with(|| json!({}));
        if known.is_object() {
            known["tailwindcss"] = VERSION.into();
        }
        packages.push(format!("tailwindcss@{VERSION}"));
    }
    if !by_vite && (!plugin || package.get("devDependencies").is_none_or(|known| known[PLUGIN].is_null())) {
        let known = package.entry("devDependencies").or_insert_with(|| json!({}));
        if known.is_object() {
            known[PLUGIN] = VERSION.into();
        }
        packages.push(format!("{PLUGIN}@{VERSION}"));
    }
    write(folder, &package).await?;
    match config {
        Some((name, text)) => put(folder, name, &if by_vite { LINE.replace(&text, "").into_owned() } else { with_plugin(&text) })?,
        None if by_vite => {}
        None => {
            let module = package.get("type").and_then(Value::as_str) == Some("module");
            put(folder, if module { "postcss.config.js" } else { "postcss.config.cjs" }, &whole(module))?;
        }
    }
    if !packages.is_empty() {
        add(folder, &packages, REPAIR_TIMEOUT).await?;
    }
    forget_prepared(folder).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configurations() {
        let old = "module.exports = { plugins: { tailwindcss: {}, autoprefixer: {} } }";
        assert_eq!(with_plugin(old), whole(false));
        let other = "export default { plugins: { 'tailwindcss': {}, 'postcss-nested': {}, autoprefixer: {} } }";
        assert_eq!(with_plugin(other), other.replace("'tailwindcss'", "\"@tailwindcss/postcss\""));
        assert_eq!(LINE.replace("{\n  tailwindcss: {},\n  a: {},\n}", ""), "{\n  a: {},\n}");
        assert!(NEW.is_match("@theme inline {") && !NEW.is_match("@tailwind base;"));
    }

    #[tokio::test]
    async fn what_fits_stays() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("a.css"), "@tailwind base;").unwrap();
        repair(folder.path()).await.unwrap();
        assert!(!folder.path().join("postcss.config.cjs").exists());
        std::fs::write(folder.path().join("a.css"), "@import \"tailwindcss\";").unwrap();
        assert!(repair(folder.path()).await.is_err());
    }
}
