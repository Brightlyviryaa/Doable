//! What a project gets from the platform before its server starts: the settings
//! of Vite or Next.js, and the packages that are not at npm.

use std::{env::var, path::Path, sync::LazyLock};

use regex::Regex;
use rigo_common::secrets::repo_root;
use serde_json::{Map, json};
use tokio::fs;
use uuid::Uuid;

use super::packages;
use crate::files;

const PLUGIN: &str = include_str!("assets/source-annotations.js");
const LOCAL: &str = include_str!("assets/vite-local.mjs");
const PUBLIC: &str = include_str!("assets/vite-public.mjs");
const NEXT: &str = include_str!("assets/next.config.ts");
const NEXT_PLUGIN: &str = include_str!("assets/nextjs-source-annotations.cjs");
/// Requests of a server that nobody answers end after a while.
const FETCH_LIMIT: &str = include_str!("assets/nextjs-fetch-timeout.cjs");
pub const FETCH_LIMIT_FILE: &str = ".doable/nextjs-fetch-timeout.cjs";
/// The settings of Vite that Vite starts with.
pub const VITE: &str = "vite.config.platform.mjs";

/// Writes a file only when it changes, as servers start again for new settings.
pub fn put(folder: &Path, name: &str, text: &str) -> Result<(), String> {
    if std::fs::read_to_string(folder.join(name)).is_ok_and(|old| old == text) {
        return Ok(());
    }
    files::write(folder, name, text)
}

static IMPORTS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^import\s.+$").expect("a constant"));
static PLUGINS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"plugins\s*:\s*\[").expect("a constant"));

/// Adds the plugin that tells the visual editor where in the source something is.
fn with_plugin(config: &str) -> String {
    let line = "import doableSourceAnnotations from \"./.doable/vite-plugin-source-annotations.js\";\n";
    let mut config = match IMPORTS.find_iter(config).last() {
        Some(last) => format!("{}\n{line}{}", &config[..last.end()], &config[last.end()..]),
        None => format!("{line}\n{config}"),
    };
    if let Some(list) = PLUGINS.find(&config).map(|found| found.end()) {
        config.insert_str(list, "\n    doableSourceAnnotations(),");
    }
    config
}

pub fn annotations(folder: &Path) -> Result<(), String> {
    put(folder, ".doable/vite-plugin-source-annotations.js", PLUGIN)?;
    let Ok(config) = std::fs::read_to_string(folder.join("vite.config.ts")) else { return Ok(()) };
    if config.contains("doable-source-annotations") || config.contains("vite-plugin-source-annotations") {
        return Ok(());
    }
    put(folder, "vite.config.ts", &with_plugin(&config))
}

/// Around the settings of the project, those that the platform needs.
pub async fn vite(folder: &Path, project: Uuid) -> Result<(), String> {
    let domain = var("DOABLE_DOMAIN").unwrap_or_default();
    let local = domain.is_empty() || domain.contains("localhost") || domain.starts_with("127.") || domain.starts_with("0.");
    let prepared = packages::read(folder).await.map(|package| packages::prepared(&package)).unwrap_or_default();
    let text = if local { LOCAL } else { PUBLIC }
        .replace("__PREWARM__", &json!(prepared).to_string())
        .replace("__PROJECT__", &project.to_string());
    put(folder, VITE, &text)
}

pub fn next(folder: &Path) -> Result<(), String> {
    put(folder, FETCH_LIMIT_FILE, FETCH_LIMIT)?;
    let kinds = ["ts", "js", "mjs", "cjs"];
    if kinds.iter().any(|kind| folder.join(format!("next.config.{kind}")).exists()) {
        return Ok(());
    }
    put(folder, "next.config.ts", NEXT)
}

/// The files of the plugin for Next.js, for a new project.
pub fn next_annotations() -> [(String, String); 2] {
    let settings = json!({ "presets": ["next/babel"], "plugins": ["./.doable/babel-plugin-source-annotations.cjs"] });
    [(".babelrc.json", format!("{settings:#}")), (".doable/babel-plugin-source-annotations.cjs", NEXT_PLUGIN.into())]
        .map(|(name, text)| (name.to_owned(), text))
}

/// Copies the packages that apps use to reach the platform.
pub async fn link(folder: &Path) -> Result<(), String> {
    let known: [(&str, &[&str]); 3] = [
        ("doable-sdk", &["src/index.ts", "src/react.ts", "src/server.ts"]),
        ("doable-data", &["src/index.ts"]),
        ("doable-ai", &["src/index.ts", "src/thinking.ts"]),
    ];
    for (name, files) in known {
        let from = repo_root().join("packages").join(name);
        let Some(package) = packages::read(&from).await else {
            tracing::warn!("{} is missing", from.display());
            continue;
        };
        let Some(called) = package.get("name").and_then(|name| name.as_str()).map(str::to_owned) else { continue };
        let hidden = ["private", "scripts", "devDependencies"];
        let package: Map<_, _> = package.into_iter().filter(|(field, _)| !hidden.contains(&&**field)).collect();
        let into = format!("node_modules/{called}");
        let text = serde_json::to_string_pretty(&package).map_err(|error| error.to_string())?;
        put(folder, &format!("{into}/package.json"), &text)?;
        for file in files.iter().chain(&["tsconfig.json"]) {
            if let Ok(text) = fs::read_to_string(from.join(file)).await {
                put(folder, &format!("{into}/{file}"), &text)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn settings_for_vite() {
        let folder = tempfile::tempdir().unwrap();
        let config = "import a from \"a\";\nimport { b } from \"b\";\n\nexport default b({ plugins: [a()] });\n";
        std::fs::write(folder.path().join("vite.config.ts"), config).unwrap();
        std::fs::write(folder.path().join("package.json"), r#"{"dependencies":{"recharts":"2"}}"#).unwrap();
        for _ in 0..2 {
            annotations(folder.path()).unwrap();
            vite(folder.path(), Uuid::nil()).await.unwrap();
        }
        let read = |name: &str| std::fs::read_to_string(folder.path().join(name)).unwrap();
        assert_eq!(
            read("vite.config.ts"),
            "import a from \"a\";\nimport { b } from \"b\";\nimport doableSourceAnnotations from \
             \"./.doable/vite-plugin-source-annotations.js\";\n\n\nexport default b({ plugins: [\n    \
             doableSourceAnnotations(),a()] });\n"
        );
        assert!(read(VITE).contains("...[\"recharts\"]]"));
        assert!(PUBLIC.contains("path: \"/preview/__PROJECT__/__hmr\""));
        link(folder.path()).await.unwrap();
        assert!(!read("node_modules/@doable/data/package.json").contains("private"));
        assert!(folder.path().join("node_modules/@doable/ai/src/thinking.ts").is_file());
    }
}
