//! Checks and fixes tool calls before the runtime's own permission step.

use std::{borrow::Cow, sync::LazyLock};

use regex::Regex;
use serde_json::Value;

use crate::limits::MAX_SCANNED_ARGS;

/// Tools left available while planning.
const PLAN_TOOLS: [&str; 12] = [
    "view",
    "grep",
    "glob",
    "ask_user",
    "report_intent",
    "read_file",
    "list_files",
    "search_files",
    "ask_clarification",
    "create_plan",
    "mark_step_complete",
    // How the runtime itself hands over a plan.
    "exit_plan_mode",
];

/// Tools whose `path` may need fixing. Smaller models mix `/app/...`, relative
/// paths and bare names, which the runtime refuses.
const PATH_TOOLS: [&str; 10] = [
    "str_replace_editor",
    "view",
    "write",
    "create_file",
    "edit_file",
    "read_file",
    "edit",
    "multi_edit",
    "str_replace",
    "create",
];

const WRITE_TOOLS: [&str; 7] = [
    "create_file",
    "edit_file",
    "write",
    "create",
    "str_replace_editor",
    "str_replace",
    "multi_edit",
];

pub fn allowed_in_plan_mode(tool: &str) -> bool {
    PLAN_TOOLS.contains(&tool)
}

/// An absolute path inside `root` for what the model most likely meant.
/// Other absolute paths are left alone for the sandbox to refuse.
pub fn normalize_path<'a>(root: &str, raw: &'a str) -> Cow<'a, str> {
    let root = root.replace('\\', "/");
    let root = root.trim_end_matches('/');
    let path = raw.replace('\\', "/");
    if raw.is_empty() {
        return raw.into();
    }
    if path == "/app" || path == "/app/" {
        return root.to_owned().into();
    }
    if let Some(rest) = path.strip_prefix("/app/") {
        return format!("{root}/{rest}").into();
    }
    if path.starts_with('/') {
        return raw.into();
    }
    let path = path.strip_prefix("./").unwrap_or(&path);
    let path = match path.strip_prefix("app/") {
        Some(rest) if !rest.is_empty() && !rest.starts_with('/') => rest,
        _ => path,
    };
    format!("{root}/{}", path.trim_start_matches('/')).into()
}

/// The arguments with their path fixed, or `None` if nothing changes.
pub fn rewrite_args(tool: &str, args: &Value, root: &str) -> Option<Value> {
    if !PATH_TOOLS.contains(&tool) {
        return None;
    }
    let raw = args.get("path")?.as_str()?;
    let fixed = normalize_path(root, raw);
    if fixed == raw {
        return None;
    }
    let mut args = args.clone();
    args["path"] = fixed.into_owned().into();
    Some(args)
}

/// Why a tool call is refused, if it is.
pub fn refusal(tool: &str, args: &Value, planning: bool, app_db: bool) -> Option<String> {
    static FILE_WRITE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)cat\s*>|<<\s*['"]?EOF|>\s*src/|>\s*\./"#).expect("valid pattern")
    });
    if tool == "bash"
        && let Some(command) = args.get("command").and_then(Value::as_str)
        && FILE_WRITE.is_match(command)
    {
        return Some(
            "Do NOT use bash/cat to write files. Use the create_file or edit_file tool instead — \
             it is faster and more reliable."
                .into(),
        );
    }
    if app_db
        && WRITE_TOOLS.contains(&tool)
        && let Some(store) = browser_store(args)
    {
        return Some(format!(
            "🚫 This project has a built-in SERVER-SIDE database. Persist data ONLY via the inbuilt \
             DB: `import {{ db }} from \"@doable/data\"` then `await db.query(sql, params)` (create \
             tables with the data.migrate tool). Do NOT use {store} as the data store — it loses \
             every row on reload and is NOT the inbuilt DB. @doable/data is PRE-LINKED (absent from \
             package.json is expected) — import it directly, never install it. (A trivial UI \
             preference like a theme toggle may still use localStorage with a plain string value.) \
             Rewrite this file to read and write through @doable/data."
        ));
    }
    if planning && !allowed_in_plan_mode(tool) {
        return Some(format!(
            "Tool '{tool}' is not available in plan mode. Use ask_clarification or create_plan \
             instead."
        ));
    }
    None
}

/// Finds app data kept in the browser, which generated apps lose on reload.
fn browser_store(args: &Value) -> Option<&'static str> {
    static PGLITE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"@electric-sql/pglite|new\s+PGlite\s*\(").expect("valid pattern")
    });
    static LOCAL_STORAGE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:localStorage|sessionStorage)\.setItem\s*\([^)]*JSON\.stringify")
            .expect("valid pattern")
    });
    // The key that holds the code differs by tool and model, so look at all.
    let mut content = String::new();
    collect(args, 3, &mut content);
    if PGLITE.is_match(&content) {
        Some("@electric-sql/pglite / new PGlite()")
    } else if LOCAL_STORAGE.is_match(&content) {
        Some("localStorage/sessionStorage")
    } else {
        None
    }
}

fn collect(value: &Value, depth: u8, out: &mut String) {
    match value {
        Value::String(text) if out.len() + text.len() <= MAX_SCANNED_ARGS => {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(text);
        }
        Value::Array(items) if depth > 0 => {
            items.iter().for_each(|item| collect(item, depth - 1, out));
        }
        Value::Object(fields) if depth > 0 => {
            fields.values().for_each(|item| collect(item, depth - 1, out));
        }
        _ => {}
    }
}
