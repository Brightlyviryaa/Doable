//! The key with which a published project asks for its database, its services
//! and the AI. Browsers see it, so it is only good for what the project uses,
//! and only on the address of the project.

use std::{collections::BTreeSet, path::Path, sync::LazyLock};

use aws_lc_rs::digest::{SHA256, digest};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use regex::Regex;
use serde_json::Value;
use tokio::task::spawn_blocking;
use url::Url;

use super::Publish;
use crate::{
    Shared, db,
    files::{self, Files},
    http::Failure,
    limits::{MAX_CHECKED, MAX_IMPORTING_FILES},
    params,
};

struct Patterns {
    tool: Regex,
    any_tool: Regex,
    action: Regex,
    name: Regex,
    /// What in the code needs which tools.
    others: Vec<(Regex, &'static [&'static str])>,
}

static PATTERNS: LazyLock<Patterns> = LazyLock::new(|| {
    let new = |pattern: &str| Regex::new(pattern).expect("a constant");
    Patterns {
        tool: new(r#"\.mcp\.call\(\s*["'`]([^"'`]+)["'`]"#),
        any_tool: new(r"\.mcp\.call\(\s*[A-Za-z_$][\w$.]*\s*[,()]|\brunMcpAgent\b"),
        action: new(r#"(?:\.integrations\.run|useIntegration(?:Query)?)\(\s*["'`]([^"'`]+)["'`]\s*,\s*["'`]([^"'`]+)["'`]"#),
        name: new(r#"["'`](mcp_[A-Za-z0-9_]+)["'`]"#),
        others: [
            (r"\.voice\.speak\s*\(", &["elevenlabs:elevenlabs-text-to-speech"][..]),
            (r"\.voice\.listen\s*\(", &["elevenlabs:elevenlabs-speech-to-text"]),
            (r"@doable/data|\bdb\.(?:query|schema)\s*\(", &["data.query", "data.schema"]),
            (r"@doable/ai|\bai\.(?:chat|chatSync)\s*\(", &["ai.chat"]),
            (r"\bai\.embed\s*\(", &["ai.embed"]),
        ]
        .map(|(pattern, tools)| (new(pattern), tools))
        .into(),
    }
});

/// The tools that some code uses. False if it can use any.
fn used(code: &str, tools: &mut BTreeSet<String>) -> bool {
    let known = &*PATTERNS;
    let mut all = known.any_tool.is_match(code);
    for name in [&known.tool, &known.name].into_iter().flat_map(|pattern| pattern.captures_iter(code)).map(|found| found[1].to_owned()) {
        // The start of a name that is put together later.
        if name.contains("${") || (name.starts_with("mcp_") && name.ends_with('_')) {
            all = true;
        } else {
            tools.insert(name);
        }
    }
    tools.extend(known.action.captures_iter(code).map(|found| format!("{}:{}", &found[1], &found[2])));
    for (pattern, names) in &known.others {
        if pattern.is_match(code) {
            tools.extend(names.iter().map(|name| (*name).to_owned()));
        }
    }
    !all
}

/// The tools that a project uses, or nothing if that cannot be known.
fn tools(folder: &Path) -> Option<Vec<String>> {
    let source = folder.join("src");
    let folder = if source.is_dir() { source } else { folder.to_owned() };
    let mut tools = BTreeSet::new();
    let mut known = true;
    let skip = |name: &str| matches!(name, "node_modules" | ".next" | "dist" | "dist-server" | "out" | ".doable" | ".git" | ".output");
    let kinds = [".ts", ".tsx", ".js", ".jsx", ".vue", ".svelte"];
    let code = Files::of(&folder, skip).filter(|file| file.size <= MAX_CHECKED as u64 && kinds.iter().any(|kind| file.name.ends_with(kind)));
    for file in code.take(MAX_IMPORTING_FILES) {
        if let Some(code) = files::read(&file.path) {
            known &= used(&code, &mut tools);
        }
    }
    (known && !tools.is_empty()).then(|| tools.into_iter().collect())
}

const KEY: &str = "VITE_DOABLE_PROJECT_KEY";
const URL: &str = "VITE_DOABLE_API_URL";

/// Keeps a variable of a project for when it is published.
async fn keep(app: &Shared, workspace: &str, publish: &Publish, (name, value): (&str, &str), about: &str) -> Result<(), Failure> {
    const QUERY: &str = "
        INSERT INTO env_vars (workspace_id, project_id, scope, key, value_encrypted, is_secret, target, description, created_by)
        VALUES ($1, $2, 'project', $3, pgp_sym_encrypt($4, $5), $3 = 'VITE_DOABLE_PROJECT_KEY', 'production', $6, $7)
        ON CONFLICT (workspace_id, COALESCE(project_id, '00000000-0000-0000-0000-000000000000'::uuid), key, target)
        DO UPDATE SET value_encrypted = excluded.value_encrypted, credentials_format = 'pgp_sym', updated_at = now()";
    let row = params![workspace, publish.project, name, value, &app.vault.passphrase, about, publish.user];
    app.db.all(QUERY, row).await?;
    Ok(())
}

async fn add(app: &Shared, workspace: &str, publish: &Publish, tools: Option<Vec<String>>, origin: &str) -> Result<String, Failure> {
    let mut random = [0; 24];
    getrandom::fill(&mut random).map_err(|error| error.to_string())?;
    let key = format!("dpk_c_{}", URL_SAFE_NO_PAD.encode(random));
    let hash = hex::encode(digest(&SHA256, key.as_bytes()));
    const QUERY: &str = "
        INSERT INTO project_api_keys (project_id, key_hash, key_prefix, tier, label, created_by, allowed_tools, allowed_origins)
        VALUES ($1, $2, $3, 'client', 'Auto-provisioned on publish', $4, $5, $6)";
    let tools = tools.as_deref().map(db::array);
    app.db.all(QUERY, params![publish.project, hash, &key[..8], publish.user, tools, db::array(&[origin])]).await?;
    keep(app, workspace, publish, (KEY, &key), "Auto-provisioned API key for published app").await?;
    // Sites have another address than the API.
    let url = ["NEXT_PUBLIC_API_URL", "API_URL"].iter().find_map(|name| std::env::var(name).ok().filter(|url| !url.is_empty()));
    if let Some(url) = url {
        keep(app, workspace, publish, (URL, &url), "API base URL for published app SDK calls").await?;
    }
    Ok(key)
}

/// The key of a project for this address, which is made the first time. There is
/// none if the project has a variable for another one.
pub async fn ensure(app: &Shared, workspace: &str, publish: &Publish, folder: &Path, url: &str) -> Result<Option<String>, Failure> {
    let folder = folder.to_owned();
    let tools = spawn_blocking(move || tools(&folder)).await?;
    let origin = Url::parse(url).map_err(|error| error.to_string())?.origin().ascii_serialization();
    // One that was removed is not the one that is kept in the variables.
    const FIND: &str = "
        SELECT id, key_hash, allowed_tools, allowed_origins FROM project_api_keys
        WHERE project_id = $1 AND tier = 'client' AND revoked_at IS NULL ORDER BY created_at LIMIT 100";
    let keys = app.db.all(FIND, params![publish.project]).await?;
    let kept = crate::routes::variables(app, workspace, Some(&publish.project.to_string()), "production").await?;
    let Some(key) = kept.get(KEY).and_then(Value::as_str).filter(|_| !keys.is_empty()) else {
        return add(app, workspace, publish, tools, &origin).await.map(Some);
    };
    let hash = hex::encode(digest(&SHA256, key.as_bytes()));
    let Some(row) = keys.iter().find(|row| row["key_hash"] == *hash) else { return Ok(None) };
    // It may be good for more than before, never for less. Nothing means all.
    let more = |known: &Value, new: Option<Vec<String>>| -> Option<Vec<String>> {
        let mut all: Vec<String> = known.as_array()?.iter().filter_map(|one| one.as_str().map(str::to_owned)).collect();
        for one in new? {
            if !all.contains(&one) {
                all.push(one);
            }
        }
        Some(all)
    };
    let (tools, origins) = (more(&row["allowed_tools"], tools), more(&row["allowed_origins"], Some(vec![origin])));
    const WIDEN: &str = "UPDATE project_api_keys SET allowed_tools = $2, allowed_origins = $3 WHERE id = $1";
    let [tools, origins] = [&tools, &origins].map(|list| list.as_deref().map(db::array));
    app.db.all(WIDEN, params![row["id"].as_str(), tools, origins]).await?;
    Ok(Some(key.to_owned()))
}

/// Puts the key in a page, for the packages of the platform.
pub fn inject(page: &str, key: &str) -> Option<String> {
    static HEAD: LazyLock<Regex> = LazyLock::new(|| Regex::new("(?i)<head(?:\\s[^>]*)?>").expect("a constant"));
    if page.contains("__DOABLE_DATA_TOKEN") {
        return None;
    }
    let at = HEAD.find(page).map_or(0, |head| head.end());
    // A key has no letters that mean something here.
    Some(format!("{}<script>window.__DOABLE_DATA_TOKEN=\"{key}\";</script>{}", &page[..at], &page[at..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_code_uses() {
        for (code, names, known) in [
            (r#"await doable.mcp.call("mcp_a_list", {})"#, &["mcp_a_list"][..], true),
            (r#"const t = { x: "mcp_a_b" }; mcp_a_c"#, &["mcp_a_b"], true),
            ("doable.mcp.call(`mcp_a_${tool}`, {})", &[], false),
            ("doable.mcp.call(tool, args)", &[], false),
            ("doable.mcp.call(name(x), args)", &[], false),
            (r#"const start = "mcp_a_";"#, &[], false),
            (r#"const { runMcpAgent } = await import("@doable/ai");"#, &["ai.chat"], false),
            ("useIntegrationQuery('slack', \"send\"); doable.integrations.run(`a`,'b')", &["a:b", "slack:send"], true),
            ("doable.voice.speak(x); db.query('')", &["data.query", "data.schema", "elevenlabs:elevenlabs-text-to-speech"], true),
            (r#"import { openai } from "openai"; openai.chat(); ai.embed (x)"#, &["ai.embed"], true),
        ] {
            let mut found = BTreeSet::new();
            assert_eq!(used(code, &mut found), known, "{code}");
            assert_eq!(found.iter().map(String::as_str).collect::<Vec<_>>(), names, "{code}");
        }
    }

    #[test]
    fn the_key_is_in_the_page_once() {
        let page = inject("<HTML><Head lang=a><title>", "k").unwrap();
        assert_eq!(page, "<HTML><Head lang=a><script>window.__DOABLE_DATA_TOKEN=\"k\";</script><title>");
        assert_eq!(inject(&page, "k"), None);
        assert!(inject("<header>", "k").unwrap().starts_with("<script>"));
    }
}
