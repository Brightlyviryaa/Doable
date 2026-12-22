//! What the AI is told before the user's message: how it works in a mode, what
//! the project is made with, and what is known about it.

use std::{
    collections::{HashMap, HashSet},
    env::var,
    path::Path,
};

use serde_json::Value;
use tokio::{fs, task::spawn_blocking};
use uuid::Uuid;

use crate::{
    App,
    context::{self, Owner},
    http::Failure,
    integrations,
    params,
    routes::{environments, project_files},
};

/// Characters of the files that describe a project.
const MAX_FILES: usize = 48_000;
/// Tools of one service that are named.
const MAX_ACTIONS: usize = 6;
const MAX_TOOLS: usize = 24;
/// Characters about what the tools of all MCP servers answer.
const MAX_SHAPES: usize = 16_000;

macro_rules! text {
    ($name:literal) => {
        include_str!(concat!("told/", $name, ".md")).trim_ascii_end()
    };
}

pub const WRONG_DATA: &str = text!("wrong-data");
pub const NOT_CONNECTED: &str = text!("not-connected");
pub const OWN_AGENT: &str = text!("own-agent");
pub const NO_TABLE: &str = text!("no-table");
pub const BROKEN: &str = text!("broken");
pub const BROKEN_DOABLE: &str = include_str!("told/broken-doable.md");
pub const BROKEN_RELATIVE: &str = include_str!("told/broken-relative.md");
pub const BROKEN_ICON: &str = include_str!("told/broken-icon.md");

/// Puts values in the places of a text that are for them.
pub fn fill(text: &str, values: &[(&str, &str)]) -> String {
    let mut full = String::with_capacity(text.len() + values.iter().map(|(_, value)| value.len()).sum::<usize>());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("{{") {
        full.push_str(before);
        let found = after.split_once("}}").and_then(|(name, after)| {
            values.iter().find(|(known, _)| *known == name).map(|(_, value)| (value, after))
        });
        rest = match found {
            Some((value, after)) => {
                full.push_str(value);
                after
            }
            None => {
                full.push_str("{{");
                after
            }
        };
    }
    full + rest
}

/// A project of TanStack Start has an entry that must not be replaced.
pub async fn is_tanstack(root: &Path) -> bool {
    let package = fs::read(root.join("package.json")).await.unwrap_or_default();
    let package: Value = serde_json::from_slice(&package).unwrap_or_default();
    const MARKS: [&str; 2] = ["@tanstack/react-start", "@lovable.dev/vite-tanstack-config"];
    if MARKS.iter().any(|mark| ["dependencies", "devDependencies"].iter().any(|kind| package[kind].get(mark).is_some())) {
        return true;
    }
    let has = async |names: [&str; 2]| {
        for name in names {
            if fs::try_exists(root.join(name)).await.unwrap_or(false) {
                return true;
            }
        }
        false
    };
    has(["src/start.tsx", "src/start.ts"]).await && has(["routeTree.gen.ts", "src/routeTree.gen.ts"]).await
}

/// Which files about a project the AI gets in a mode, and what is said about them.
fn of_mode(mode: &str) -> (&'static [&'static str], &'static str) {
    match mode {
        "plan" => (
            &["identity.md", "knowledge.md", "memory.md", "architecture.md", "schema.md"],
            "You are helping plan the next steps for this project. Use the project identity and knowledge base to make \
             informed suggestions. If .doable/plan.md exists, read it with read_file for context on existing plans.",
        ),
        "chat" => (
            &["identity.md", "instructions.md", "memory.md", "user.md", "knowledge.md"],
            "You are answering questions about this project. Use the project identity and instructions to stay consistent. \
             Check memory for recent context. Adapt to user preferences.",
        ),
        _ => (
            &[
                "identity.md", "soul.md", "user.md", "instructions.md", "knowledge.md", "memory.md", "boot.md", "tools.md",
                "design-system.md", "schema.md", "architecture.md", "api-reference.md", "agents.md", "heartbeat.md",
            ],
            "You are working inside a project. Follow the project's identity, knowledge, and instructions precisely. Apply \
             the design soul. Reference memory for prior context. Respect user preferences. If .doable/plan.md exists, read \
             it with read_file and follow the plan step by step.",
        ),
    }
}

/// The files of the workspace, the project and the user as one set: some are
/// joined, of others the most particular one counts.
fn joined(scopes: [Vec<Value>; 3]) -> Vec<(String, String)> {
    let mut names: Vec<String> = Vec::new();
    let mut found: HashMap<String, Vec<String>> = HashMap::new();
    for file in scopes.into_iter().flatten() {
        let (Some(name), Some(content)) = (file["filename"].as_str(), file["content"].as_str()) else { continue };
        if !found.contains_key(name) {
            names.push(name.to_owned());
        }
        found.entry(name.to_owned()).or_default().push(content.trim().to_owned());
    }
    let join = |name: String| {
        let mut parts = found.remove(&name).unwrap_or_default();
        let content = if context::is_joined(&name) {
            parts.retain(|part| !part.is_empty());
            parts.join("\n\n---\n\n")
        } else {
            parts.pop().unwrap_or_default()
        };
        (name, content)
    };
    names.into_iter().map(join).filter(|(_, content)| !content.is_empty()).collect()
}

fn describe(files: &[(String, String)], mode: &str) -> String {
    let (wanted, about) = of_mode(mode);
    let mut text = format!("<project-context-preamble>\n{about}\n</project-context-preamble>");
    let mut left = MAX_FILES.saturating_sub(text.len());
    let usual = wanted.iter().filter_map(|wanted| files.iter().find(|(name, _)| name == wanted));
    let others = files.iter().filter(|(name, _)| context::label(name).is_none());
    for (name, content) in usual.chain(others) {
        let label = context::label(name).map_or_else(|| format!("Custom: {name}"), str::to_owned);
        let mut block = format!("<context-file name=\"{name}\" label=\"{label}\">\n{content}\n</context-file>");
        let mut end = content.len();
        if block.len() > left {
            if left < 300 {
                break;
            }
            // Whole lines, as many as fit.
            end = 0;
            for line in content.split_inclusive('\n') {
                if end + line.len() > left - 200 {
                    break;
                }
                end += line.len();
            }
            if end < 100 {
                break;
            }
            block = format!(
                "<context-file name=\"{name}\" label=\"{label}\" truncated=\"true\">\n{}\n\n[... truncated to fit context \
                 budget]\n</context-file>",
                content[..end].trim_end()
            );
        }
        // After one that was cut there are no more.
        left = if end == content.len() { left - block.len() } else { 0 };
        text.push_str("\n\n");
        text.push_str(&block);
    }
    text
}

/// Rules, instructions and skills that were chosen for a project.
async fn chosen(app: &App, workspace: &str, project: Uuid) -> Result<String, Failure> {
    const RULES: &str = "
        SELECT id, rule_name AS name, content FROM context_rules
        WHERE CASE WHEN $3::uuid IS NULL THEN workspace_id = $1 AND scope = 'workspace'
          ELSE id IN (SELECT rule_id FROM environment_rule_refs WHERE environment_id = $3) END
        UNION ALL
        SELECT id, rule_name, content FROM context_rules
        WHERE workspace_id = $1 AND scope = 'project' AND project_id = $2
          AND ($3::uuid IS NULL OR id NOT IN (SELECT rule_id FROM environment_rule_refs WHERE environment_id = $3))
        ORDER BY name, id";
    const SKILLS: &str = "
        SELECT s.skill_name AS name FROM context_skills s JOIN environment_skill_refs r ON r.skill_id = s.id
        WHERE r.environment_id = $1 ORDER BY s.skill_name";
    const INSTRUCTIONS: &str = "
        SELECT filename AS name, content FROM environment_instructions WHERE environment_id = $1 ORDER BY filename";
    let environment = environments::chosen(app, workspace, project).await?;
    let environment = environment.as_ref().and_then(|(row, _)| row["id"].as_str());
    let mut text = String::new();
    let mut add = |tag: &str, rows: &[Value], shown: &dyn Fn(&str, &str) -> String| {
        if rows.is_empty() {
            return;
        }
        let field = |row: &Value, name: &str| row[name].as_str().unwrap_or_default().to_owned();
        let rows: Vec<_> = rows.iter().map(|row| shown(&field(row, "name"), &field(row, "content"))).collect();
        text.push_str(&format!("\n\n<{tag}>\n{}\n</{tag}>", rows.join("\n")));
    };
    let rules = app.db.all(RULES, params![workspace, project, environment]).await?;
    if let Some(id) = environment {
        add("environment-skills", &app.db.all(SKILLS, params![id]).await?, &|name, _| format!("  - /{name}"));
    }
    add("rules", &rules, &|name, content| format!("<rule name=\"{name}\">\n{content}\n</rule>"));
    if let Some(id) = environment {
        let rows = app.db.all(INSTRUCTIONS, params![id]).await?;
        add("environment-instructions", &rows, &|name, content| {
            format!("<instruction file=\"{name}\">\n{content}\n</instruction>")
        });
    }
    Ok(text)
}

/// The name of a tool as the AI knows it.
fn plain(name: &str) -> String {
    name.chars().map(|one| if one.is_ascii_alphanumeric() { one.to_ascii_lowercase() } else { '_' }).collect()
}

/// The services that are connected, with names of variables but no values.
async fn services(app: &App, workspace: &str, project: Uuid, user: Uuid) -> Result<Option<String>, Failure> {
    const CONNECTED: &str = "
        SELECT DISTINCT ON (integration_id) id, integration_id AS service FROM integration_connections
        WHERE workspace_id = $1 AND status = 'active'
          AND (scope = 'workspace' OR (scope = 'project' AND project_id = $2) OR (scope = 'user' AND user_id = $3))
        ORDER BY integration_id, scope DESC, updated_at DESC";
    let mut lines = Vec::new();
    for row in app.db.all(CONNECTED, params![workspace, project, user]).await? {
        let (Some(id), Some(connection)) = (row["service"].as_str(), row["id"].as_str()) else { continue };
        let Some(service) = integrations::find(id) else { continue };
        let keys = &service["envKeyMap"];
        let hint = [&keys["runtimeHint"], &service["description"]].into_iter().find_map(Value::as_str);
        let mut line = format!(
            "- {id} ({}): {}", service["displayName"].as_str().unwrap_or(id), hint.unwrap_or("Connected service.")
        );
        if keys.is_object() {
            let secret = integrations::credentials(app, connection, workspace).await.unwrap_or_else(|error| {
                tracing::warn!("the keys of {id} cannot be read: {error:?}");
                None
            });
            let secret = secret.unwrap_or_default();
            for (kind, about) in [("client", "Client env (in import.meta.env)"), ("server", "Server env")] {
                let is_set = |field: &str| !matches!(&secret[field], Value::Null) && secret[field] != "";
                let names = keys[kind].as_object().into_iter().flatten().filter(|(field, _)| is_set(field));
                let names = names.filter_map(|(_, name)| name.as_str());
                let is_public = |name: &&str| ["VITE_", "NEXT_PUBLIC_", "NUXT_PUBLIC_", "PUBLIC_"].iter().any(|start| name.starts_with(start));
                let names: Vec<_> = names.filter(|name| kind == "client" || !is_public(name)).collect();
                if !names.is_empty() {
                    line.push_str(&format!(" {about}: {}.", names.join(", ")));
                }
            }
        }
        let actions: Vec<_> = service["actions"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        if !actions.is_empty() {
            let start = format!("{}_", plain(id));
            let shown = actions.iter().take(MAX_ACTIONS).map(|action| {
                let name = plain(action);
                format!("{start}{} (actionName: \"{action}\")", name.strip_prefix(&start).unwrap_or(&name))
            });
            let shown = shown.collect::<Vec<_>>().join(", ");
            let more = actions.len().saturating_sub(MAX_ACTIONS);
            let more = if more > 0 { format!(", +{more} more") } else { String::new() };
            line.push_str(&format!(" SDK tools (useIntegration, NOT doable.mcp.call): {shown}{more}."));
        }
        if id == "supabase" {
            line.push_str(text!("supabase-tools"));
        }
        lines.push(line);
    }
    Ok((!lines.is_empty()).then(|| fill(text!("services"), &[("lines", &lines.join("\n"))])))
}

fn short(text: &str, most: usize) -> String {
    let mut short = String::new();
    for word in text.split_whitespace() {
        if short.len() > most * 4 {
            break;
        }
        if !short.is_empty() {
            short.push(' ');
        }
        short.push_str(word);
    }
    short.chars().take(most).collect()
}

/// The MCP servers that were added, whose tools the app that is built can call.
async fn servers(app: &App, workspace: &str, project: Uuid, user: Uuid) -> Result<Option<String>, Failure> {
    const SERVERS: &str = "
        SELECT name, description, capabilities_cache->'tools'->'list' AS tools FROM mcp_connectors
        WHERE workspace_id = $1 AND status = 'active' AND coalesce(server_command, '') NOT LIKE 'builtin:%'
          AND name <> ALL (ARRAY['Presentation Builder', 'Spreadsheet Builder', 'Markdown Builder', 'PDF Builder', 'NotebookLM'])
          AND (scope = 'workspace' OR (scope = 'project' AND project_id = $2) OR (scope = 'user' AND created_by = $3))
        ORDER BY name, id";
    let mut left = MAX_SHAPES;
    let mut lines = Vec::new();
    for row in app.db.all(SERVERS, params![workspace, project, user]).await? {
        let name = row["name"].as_str().unwrap_or_default();
        let about = row["description"].as_str().filter(|about| !about.is_empty());
        lines.push(format!("- **{name}**{}", about.map(|about| format!(" — {about}")).unwrap_or_default()));
        let tools = row["tools"].as_array().map(Vec::as_slice).unwrap_or_default();
        if tools.is_empty() {
            lines.push("    (tools load on first use — call `doable.mcp.list()` at runtime to discover them)".into());
        }
        for tool in tools.iter().take(MAX_TOOLS) {
            let text = |field: &str| tool[field].as_str().filter(|text| !text.is_empty());
            let about = text("description").map(|about| format!(" — {}", short(about, 140))).unwrap_or_default();
            lines.push(format!("    - `mcp_{}_{}`{about}", plain(name), plain(text("name").unwrap_or_default())));
            if let Some(shape) = text("outputShape").filter(|_| left > 0) {
                let shape = short(shape, 1800);
                left = left.saturating_sub(shape.len());
                lines.push(format!("        ↳ REAL response shape (bind to these EXACT keys): {shape}"));
            }
        }
        if tools.len() > MAX_TOOLS {
            let more = tools.len() - MAX_TOOLS;
            lines.push(format!("    - …and {more} more (call `doable.mcp.list()` to enumerate all)"));
        }
    }
    Ok((!lines.is_empty()).then(|| fill(text!("mcp-servers"), &[("lines", &lines.join("\n"))])))
}

fn is_on(name: &str) -> bool {
    var(name).map_or(true, |value| value != "0")
}

/// The names of the files, and the packages.
async fn made_of(root: &Path) -> Result<String, Failure> {
    let mut text = String::new();
    let Ok(package) = fs::read(root.join("package.json")).await else { return Ok(text) };
    let folder = root.to_owned();
    let mut names = spawn_blocking(move || project_files::shown(&folder).map(|file| file.name).collect::<Vec<_>>()).await?;
    names.sort_unstable();
    if !names.is_empty() {
        text.push_str(&format!("\n\nCurrent project files:\n{}", names.join("\n")));
    }
    if let Ok(package) = serde_json::from_slice::<Value>(&package) {
        let names = |kind: &str| {
            let names: Vec<_> = package[kind].as_object().into_iter().flatten().map(|(name, _)| name.as_str()).collect();
            if names.is_empty() { "(none)".into() } else { names.join(", ") }
        };
        let mut linked = vec!["@doable/sdk"];
        linked.extend(is_on("DOABLE_APP_DB_ENABLED").then_some("@doable/data"));
        linked.extend(is_on("DOABLE_APP_AI_ENABLED").then_some("@doable/ai"));
        text.push_str(&format!(
            "\n\nInstalled dependencies: {}\nInstalled devDependencies: {}\nPre-installed (do NOT install, do NOT add to \
             package.json): {}",
            names("dependencies"), names("devDependencies"), linked.join(", ")
        ));
    }
    Ok(text)
}

/// Whose turn it is, and in what.
pub struct About<'a> {
    pub mode: &'a str,
    pub project: Uuid,
    pub workspace: &'a str,
    pub user: Uuid,
}

impl About<'_> {
    /// What is known about the project.
    async fn context(&self, app: &App, root: &Path) -> Result<String, Failure> {
        let (workspace, project, user) = (self.workspace, self.project, self.user);
        let files = joined([
            Owner::workspace(workspace).files(app).await?,
            Owner::project(project).complete(app).await?,
            Owner::user(user, workspace).files(app).await?,
        ]);
        let mut text = format!("\n\n{}", describe(&files, self.mode));
        text.push_str(&chosen(app, workspace, project).await?);
        let services = services(app, workspace, project, user).await?;
        let servers = servers(app, workspace, project, user).await?;
        for part in [services, servers].into_iter().flatten() {
            text.push_str("\n\n");
            text.push_str(&part);
        }
        text.push_str(&format!(
            "\n\nNotebookLM MCP: always pass `user_token: \"{user}\"` in every call to generate_summary, ask_question, \
             list_sources, generate_infographic, and check_infographic_status. Never omit it."
        ));
        let (database, ai) = (is_on("DOABLE_APP_DB_ENABLED"), is_on("DOABLE_APP_AI_ENABLED"));
        for (is_on, part) in [(database, text!("app-db")), (ai, text!("app-ai")), (ai && database, text!("app-ai-search"))] {
            if is_on {
                text.push_str("\n\n");
                text.push_str(part);
            }
        }
        text.push_str(&made_of(root).await?);
        Ok(text)
    }

    /// All of it. `runs` is whether the project has a preview.
    pub async fn tell(&self, app: &App, root: &Path, runs: bool) -> Result<String, Failure> {
        let context = match self.mode {
            "visual-edit" => String::new(),
            _ => self.context(app, root).await?,
        };
        if self.mode == "chat" {
            return Ok(fill(text!("chat"), &[("context", &format!("PROJECT CONTEXT:\n{context}\n"))]));
        } else if self.mode == "plan" {
            let begun = if fs::try_exists(root.join("package.json")).await? { include_str!("told/plan-begun.md") } else { "" };
            let begun = begun.strip_suffix('\n').unwrap_or(begun);
            return Ok(fill(text!("plan"), &[("begun", begun), ("context", &context)]));
        }
        const MADE: &str = "
            SELECT framework_id, EXISTS (SELECT FROM github_connections WHERE project_id = p.id) AS imported
            FROM projects p WHERE id = $1";
        let made = app.db.one(MADE, params![self.project]).await?.unwrap_or_default();
        let next = made["framework_id"] == "nextjs-app";
        let mut framework = if next { text!("nextjs-app") } else { text!("vite-react") }.to_owned();
        if is_tanstack(root).await {
            framework.push_str("\n\n");
            framework.push_str(text!("tanstack-start"));
        }
        if made["imported"] == true {
            framework.push_str("\n\n");
            framework.push_str(text!("imported"));
        }
        let preview = |about: &str| if runs { format!("\n{about}: /preview/{}/", self.project) } else { String::new() };
        Ok(if self.mode == "visual-edit" {
            fill(text!("visual-edit"), &[("framework", &framework), ("preview", &preview("Preview"))])
        } else {
            let values = [("framework", &*framework), ("preview", &preview("Live preview")), ("context", &context)];
            fill(text!("agent"), &values)
        })
    }
}

/// The names of the tools that the AI may use in a mode.
pub async fn tools(app: &App, mode: &str, tools: &[Value]) -> Result<Vec<Value>, Failure> {
    const PLANNING: [&str; 3] = ["ask_clarification", "create_plan", "mark_step_complete"];
    const READING: [&str; 3] = ["read_file", "list_files", "search_files"];
    const ALLOWED: &str = "SELECT allowed_tools FROM mode_tool_config WHERE mode = $1";
    let allowed = app.db.one(ALLOWED, params![mode]).await?;
    let allowed: Option<HashSet<_>> = allowed.as_ref().map(|row| {
        row["allowed_tools"].as_array().into_iter().flatten().filter_map(Value::as_str).collect()
    });
    let may = |tool: &&Value| {
        let name = tool["name"].as_str().unwrap_or_default();
        match &allowed {
            Some(allowed) => allowed.contains(name),
            None if mode == "plan" => PLANNING.contains(&name) || READING.contains(&name),
            None => !PLANNING.contains(&name),
        }
    };
    Ok(tools.iter().filter(may).cloned().collect())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn values_are_not_read_as_places() {
        assert_eq!(fill("a {{x}} {{ y {{z}}", &[("x", "{{z}}"), ("z", "1")]), "a {{z}} {{ y 1");
    }

    #[test]
    fn files_are_joined_and_cut() {
        let file = |name: &str, content: &str| json!({ "filename": name, "content": content });
        let files = joined([
            vec![file("identity.md", "of the workspace"), file("mine.md", "kept")],
            vec![file("identity.md", "of the project"), file("memory.md", &"a line\n".repeat(10_000))],
            vec![],
        ]);
        assert_eq!(files[0], ("identity.md".into(), "of the project".into()));
        let text = describe(&files, "chat");
        assert!(text.contains("label=\"Identity\"") && text.contains("truncated=\"true\""));
        assert!(text.len() <= MAX_FILES, "{}", text.len());
        assert!(!text.contains("mine.md"));
        let text = describe(&files[..2], "chat");
        assert!(text.ends_with("<context-file name=\"mine.md\" label=\"Custom: mine.md\">\nkept\n</context-file>"));
    }
}
