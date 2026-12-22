//! The packages that a project needs: installing them, finding those that are
//! missing, and repairing what often breaks.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};

use regex::Regex;
use serde_json::{Map, Value, json};
use tokio::{fs, task::spawn_blocking};

use crate::{
    limits::{MAX_CHECKED, MAX_IMPORTING_FILES, REPAIR_TIMEOUT},
    run::{Output, run_with},
};

/// Asks npm. What the project or its packages want to run on an install is not
/// run: that would be outside of the sandbox.
pub async fn npm(folder: &Path, packages: &[String], limit: Duration) -> Result<Output, String> {
    let registry = std::env::var("NPM_CONFIG_REGISTRY").unwrap_or_else(|_| "https://registry.npmjs.org/".into());
    let mut args = vec![
        "install", "--ignore-scripts", "--legacy-peer-deps", "--include=dev", "--no-audit", "--no-fund", "--git=git",
        "--registry", &registry, "--",
    ];
    args.extend(packages.iter().map(String::as_str));
    let settings = [("NODE_ENV", "development"), ("FORCE_COLOR", "0")];
    run_with(folder, "npm", &args, &settings, limit).await
}

/// The same, where it has to work.
pub async fn add(folder: &Path, packages: &[String], limit: Duration) -> Result<(), String> {
    let done = npm(folder, packages, limit).await?;
    if done.ok {
        return Ok(());
    }
    Err(format!("npm install failed:\n{}\n{}", String::from_utf8_lossy(&done.out), done.error))
}

pub async fn read(folder: &Path) -> Option<Map<String, Value>> {
    let text = fs::read(folder.join("package.json")).await.ok()?;
    match serde_json::from_slice(&text).ok()? {
        Value::Object(package) => Some(package),
        _ => None,
    }
}

pub async fn write(folder: &Path, package: &Map<String, Value>) -> Result<(), String> {
    let text = serde_json::to_string_pretty(package).map_err(|error| error.to_string())?;
    super::setup::put(folder, "package.json", &(text + "\n"))
}

/// The version that a project wants of a package.
pub fn wanted<'a>(package: &'a Map<String, Value>, name: &str) -> Option<&'a str> {
    ["dependencies", "devDependencies"].iter().find_map(|kind| package.get(*kind)?.get(name)?.as_str())
}

pub fn major(range: &str) -> Option<u32> {
    let start = range.find(|letter: char| letter.is_ascii_digit())?;
    let digits = &range[start..];
    digits[..digits.find(|letter: char| !letter.is_ascii_digit()).unwrap_or(digits.len())].parse().ok()
}

static IMPORT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:^|[\s;])(?:import|export)\s+(?:[^"';]*?\s+from\s+|\(\s*)?["']([^"']+)["']"#).expect("a constant")
});
static NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(@[a-z0-9-]+/)?[a-z0-9][a-z0-9\-_.]{0,213}$").expect("a constant")
});
/// How Vite says that it cannot find something.
static MISSING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:Could not resolve|Failed to resolve import)\s+\\?"([^"\\]+)"#).expect("a constant")
});

/// The package that an import is from, if it is from one.
fn package(import: &str) -> Option<&str> {
    let not = [".", "/", "@/", "node:", "data:", "http"];
    if not.iter().any(|start| import.starts_with(start)) {
        return None;
    }
    let parts = if import.starts_with('@') { 2 } else { 1 };
    let end = import.match_indices('/').nth(parts - 1).map_or(import.len(), |(at, _)| at);
    // Those of the platform are linked, not installed.
    Some(&import[..end]).filter(|name| NAME.is_match(name) && !name.starts_with("@doable/"))
}

/// The packages that Vite did not find, from what it said.
pub fn not_found(said: &str) -> Vec<String> {
    let names: BTreeSet<_> = MISSING.captures_iter(said).filter_map(|found| package(found.get(1)?.as_str())).collect();
    names.into_iter().map(str::to_owned).collect()
}

/// What Node has itself. In the code of a page these are packages, which stand
/// in for them.
const BUILTIN: [&str; 40] = [
    "assert", "async_hooks", "buffer", "child_process", "cluster", "console", "constants", "crypto", "dgram", "diagnostics_channel",
    "dns", "events", "fs", "http", "http2", "https", "inspector", "module", "net", "os", "path", "perf_hooks", "process", "punycode",
    "querystring", "readline", "stream", "string_decoder", "sys", "timers", "tls", "tty", "url", "util", "v8", "vm", "wasi",
    "worker_threads", "zlib", "repl",
];
const SOURCES: [&str; 8] = ["src", "app", "pages", "components", "lib", "hooks", "services", "utils"];

fn imports(folder: &Path, depth: usize, left: &mut usize, found: &mut BTreeSet<String>) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let (path, name) = (entry.path(), entry.file_name());
        let name = name.to_string_lossy();
        let Ok(kind) = entry.file_type() else { continue };
        if name.starts_with('.') || name == "node_modules" || *left == 0 {
            continue;
        }
        if kind.is_dir() {
            if depth < 6 && (depth > 0 || SOURCES.contains(&&*name)) {
                imports(&path, depth + 1, left, found);
            }
            continue;
        }
        let kinds = ["ts", "tsx", "js", "jsx", "mjs", "cjs"];
        let is_code = path.extension().is_some_and(|kind| kinds.iter().any(|known| kind == *known));
        if !kind.is_file() || !is_code || entry.metadata().map_or(true, |file| file.len() > MAX_CHECKED as u64) {
            continue;
        }
        *left -= 1;
        let Ok(code) = std::fs::read_to_string(&path) else { continue };
        let names = IMPORT.captures_iter(&code).filter_map(|found| package(found.get(1)?.as_str()));
        // Settings beside the code run in Node.
        let names = names.filter(|name| depth > 0 || !BUILTIN.contains(name));
        found.extend(names.map(str::to_owned));
    }
}

/// What the code of a project imports and is not installed, whether or not
/// `package.json` has it.
pub async fn missing(folder: &Path) -> Vec<String> {
    let folder: PathBuf = folder.into();
    let search = move || {
        if !folder.join("package.json").is_file() {
            return Vec::new();
        }
        let (mut found, mut left) = (BTreeSet::new(), MAX_IMPORTING_FILES);
        imports(&folder, 0, &mut left, &mut found);
        found.into_iter().filter(|name| !folder.join("node_modules").join(name).exists()).collect()
    };
    spawn_blocking(search).await.unwrap_or_default()
}

/// Packages that import another one without npm installing it. Without that one,
/// the page stays empty.
const NEED_REACT_IS: [&str; 3] = ["recharts", "react-redux", "react-beautiful-dnd"];

/// Of these, those that a project has. Vite prepares them before the first page.
pub fn prepared(package: &Map<String, Value>) -> Vec<&'static str> {
    let known = ["recharts", "react-is", "react-redux", "react-beautiful-dnd"];
    known.into_iter().filter(|name| wanted(package, name).is_some()).collect()
}

/// Whether a package is there with the file that it starts with.
async fn is_whole(folder: &Path, name: &str) -> bool {
    let folder = folder.join("node_modules").join(name);
    let Some(package) = read(&folder).await else { return false };
    if package.get("name").and_then(Value::as_str).is_none_or(str::is_empty) {
        return false;
    }
    let field = |name: &str| package.get(name).and_then(Value::as_str);
    let exported = package.get("exports").map(|exports| if exports.is_string() { exports } else { &exports["."] });
    let exported = exported.and_then(|entry| {
        let ways = ["import", "require", "default"];
        entry.as_str().or_else(|| ways.iter().find_map(|way| entry[*way].as_str()))
    });
    let entry = field("main").or_else(|| field("module")).or(exported).unwrap_or("index.js");
    let entry = folder.join(entry.trim_start_matches("./"));
    let with = PathBuf::from(format!("{}.js", entry.display()));
    entry.exists() || with.exists() || entry.join("index.js").exists()
}

pub async fn forget_prepared(folder: &Path) {
    let _ = fs::remove_dir_all(folder.join("node_modules/.vite")).await;
}

/// Installs `react-is` if a package needs it and it is missing or broken.
pub async fn repair(folder: &Path) -> Result<(), String> {
    const PEER: &str = "react-is";
    let Some(mut package) = read(folder).await else { return Ok(()) };
    if !NEED_REACT_IS.iter().any(|name| wanted(&package, name).is_some()) || is_whole(folder, PEER).await {
        return Ok(());
    }
    // It has to be as new as React.
    let react = ["react", "react-dom"].iter().find_map(|name| wanted(&package, name)).and_then(major);
    if package.get("dependencies").is_none_or(|known| known[PEER].is_null()) {
        let version = react.map_or_else(|| "*".into(), |major| format!("^{major}"));
        let known = package.entry("dependencies").or_insert_with(|| json!({}));
        if known.is_object() {
            known[PEER] = version.into();
            write(folder, &package).await?;
        }
    }
    let _ = fs::remove_dir_all(folder.join("node_modules").join(PEER)).await;
    let version = react.map_or_else(|| "latest".into(), |major| format!("^{major}"));
    add(folder, &[format!("{PEER}@{version}")], REPAIR_TIMEOUT).await?;
    if !is_whole(folder, PEER).await {
        return Err(format!("{PEER} is still broken"));
    }
    forget_prepared(folder).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packages_of_imports() {
        assert_eq!(package("@radix-ui/react-tabs/dist"), Some("@radix-ui/react-tabs"));
        assert_eq!(package("lodash/get"), Some("lodash"));
        for other in ["./a", "/a", "@/a", "node:fs", "https://a.b/c", "@doable/data", "--force", "A B"] {
            assert_eq!(package(other), None, "{other}");
        }
        let said = r#"X [ERROR] Could not resolve "react-is" {"m":"Failed to resolve import \"dayjs/x\" from \"src/A.tsx\""}"#;
        assert_eq!(not_found(said), ["dayjs", "react-is"]);
        assert_eq!((major("^19.0.1"), major(">=4"), major("latest")), (Some(19), Some(4), None));
    }

    #[tokio::test]
    async fn what_is_missing_and_what_is_broken() {
        let folder = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| {
            let path = folder.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write("src/a/B.tsx", "import {\n  a,\n} from 'one/x';\nimport \"two\";\nexport * from \"./c\"; import 'events';\nimport d from \"@s/three\"");
        write("docs/a.ts", "import x from 'four'");
        write("main.ts", "import x from 'five'; import path from \"path\"");
        assert!(missing(folder.path()).await.is_empty());
        write("package.json", "{}");
        write("node_modules/two/package.json", r#"{"name":"two","exports":{".":{"import":"./x.mjs"}}}"#);
        assert_eq!(missing(folder.path()).await, ["@s/three", "events", "five", "one"]);
        assert!(!is_whole(folder.path(), "two").await);
        write("node_modules/two/x.mjs", "");
        assert!(is_whole(folder.path(), "two").await);
        repair(folder.path()).await.unwrap();
    }
}
