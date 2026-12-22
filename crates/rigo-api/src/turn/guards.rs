//! What the AI may not write into a project, with what to tell it instead.

use std::{path::Path, sync::LazyLock};

use regex::Regex;
use serde_json::{Value, json};
use uuid::Uuid;

use super::told;
use crate::{App, apart, http::Failure, limits::MAX_CHECKED, params, supabase};

macro_rules! regex {
    ($text:expr) => {{
        static FOUND: LazyLock<Regex> = LazyLock::new(|| Regex::new($text).expect("a constant"));
        &*FOUND
    }};
}

/// Settings that previews and builds need as they are.
fn is_fixed(name: &str) -> bool {
    let name = name.rsplit('/').next().unwrap_or(name);
    let kinds = ["js", "mjs", "cjs", "ts"];
    let known = ["vite", "postcss", "tailwind", "next"];
    let of = |start: &str| name.strip_prefix(start).and_then(|rest| rest.strip_prefix(".config."));
    known.iter().filter_map(|start| of(start)).any(|end| kinds.contains(&end))
        || name == "vite.config.platform.mjs"
        || name.starts_with(".postcssrc")
        // It decides which programs npm runs, and where it gets packages.
        || name == ".npmrc"
}

/// What keeps the start of a project of TanStack Start from working.
fn hijacks(name: &str, content: &str, before: Option<&str>) -> Option<&'static str> {
    let has_head = |text: &str| regex!(r"<HeadContent\b|<head[\s/>]").is_match(text);
    match name {
        "src/routes/__root.tsx" if before.is_some_and(has_head) && !has_head(content) => Some(
            "src/routes/__root.tsx must keep its TanStack Start document shell \
             (<html><head><HeadContent/></head><body>…<Scripts/></body></html>). <HeadContent/> injects the stylesheet \
             <link> and <title>; removing it makes the app render completely UNSTYLED with no title. Edit inside the \
             shell, but never strip <HeadContent/> / the <head>.",
        ),
        "src/main.tsx" | "src/main.ts" | "main.tsx" => Some(
            "This is a TanStack Start project — its entry is src/start.tsx, not a CSR src/main.tsx. Do NOT create a \
             main.tsx / createRoot entry: under TanStack's dev middleware the React preamble is never injected and the \
             preview goes blank. Add pages as file routes under src/routes/ and edit components under src/components/ \
             instead.",
        ),
        "src/start.tsx" | "src/start.ts" => Some(
            "src/start.* is the fixed TanStack Start bootstrap and must not be rewritten or stubbed. Edit routes \
             (src/routes/) and components (src/components/) instead — never the entry.",
        ),
        "index.html"
            if !regex!(r"src/start(\.tsx)?").is_match(content) || regex!(r"src/main\.(t|j)sx?").is_match(content) =>
        {
            Some(
                "index.html must keep its TanStack Start entry script (/src/start.tsx). Do NOT repoint it at a CSR \
                 /src/main.tsx — that blanks the preview. Leave index.html's entry as imported and add functionality \
                 via routes and components.",
            )
        }
        _ => None,
    }
}

/// A chat over MCP servers that reads the calls of tools out of the text of a
/// model breaks as soon as the model writes them in another way.
fn reads_calls_itself(content: &str) -> bool {
    let is = |found: &Regex| found.is_match(content);
    let talks = is(regex!(r"\bai\.chat(Sync)?\s*\(")) && is(regex!(r"\.mcp\.call\s*\("));
    let parses = is(regex!(r"\.match\s*\(")) && is(regex!(r"JSON\.parse\s*\(")) && is(regex!(r#"(?i)["'`]tool["'`]|\{[^}]*\btool\b"#));
    talks && !is(regex!(r"\brunMcpAgent\b")) && (parses || is(regex!(r"(?i)\[/?TOOL_CALL\]")))
}

/// Names of tables in `.from('name')`.
fn tables(content: &str) -> Vec<&str> {
    let mut names = Vec::new();
    for found in regex!(r#"\.from\(\s*["'`]([A-Za-z_][A-Za-z0-9_]*)["'`]"#).captures_iter(content) {
        if let Some(name) = found.get(1).map(|name| name.as_str()).filter(|name| !names.contains(name)) {
            names.push(name);
        }
    }
    names
}

/// Whose turn it is, and in which project.
#[derive(Clone)]
pub struct Place {
    pub project: Uuid,
    pub workspace: String,
    pub user: Uuid,
}

impl Place {
    /// The project at Supabase that this one has its data in, if any. The id is
    /// not always known.
    pub async fn supabase(&self, app: &App) -> Result<Option<Option<String>>, Failure> {
        const QUERY: &str = "
            SELECT metadata->>'projectRef' AS reference FROM integration_connections
            WHERE workspace_id = $1 AND integration_id = 'supabase'
              AND (scope = 'workspace' OR (scope = 'project' AND project_id = $2) OR (scope = 'user' AND user_id = $3))
            ORDER BY scope = 'project' DESC, metadata->>'projectRef' IS NULL, updated_at DESC LIMIT 1";
        let row = app.db.one(QUERY, params![&self.workspace, self.project, self.user]).await?;
        Ok(row.map(|row| row["reference"].as_str().filter(|id| !id.is_empty()).map(str::to_owned)))
    }

    async fn data(&self, app: &App, content: &str) -> Result<Option<String>, Failure> {
        let inbuilt = regex!(r#"["'`]@doable/data["'`]"#).is_match(content);
        let client = regex!(r#"["'`]@supabase/supabase-js["'`]"#).is_match(content);
        let tables = if client || regex!(r"\bsupabase\b").is_match(content) { tables(content) } else { Vec::new() };
        if !inbuilt && !client && tables.is_empty() {
            return Ok(None);
        }
        let Some(reference) = self.supabase(app).await? else {
            return Ok(client.then(|| told::NOT_CONNECTED.into()));
        };
        if inbuilt {
            return Ok(Some(told::WRONG_DATA.into()));
        }
        let Some(reference) = reference.filter(|_| !tables.is_empty()) else { return Ok(None) };
        let Some(token) = supabase::token(app, self.user, &self.workspace).await? else { return Ok(None) };
        const TABLES: &str = "select tablename from pg_tables where schemaname = 'public' order by tablename";
        // Without an answer, it may be right.
        let Ok(Value::Array(known)) = supabase::query(app, &token, &reference, TABLES).await else { return Ok(None) };
        let known: Vec<_> = known.iter().filter_map(|row| row["tablename"].as_str()).collect();
        let missing: Vec<_> = tables.iter().filter(|name| !known.contains(name)).map(|name| format!("'{name}'")).collect();
        if missing.is_empty() {
            return Ok(None);
        }
        let known = match known.len() {
            0 => "Your Supabase project currently has no tables.".into(),
            _ => format!("Tables that currently exist in your project: {}.", known.join(", ")),
        };
        Ok(Some(told::fill(told::NO_TABLE, &[("tables", &missing.join(", ")), ("known", &known)])))
    }

    /// Why the AI may not write this, if so.
    pub async fn refuses(&self, app: &App, name: &str, content: &str) -> Result<Option<String>, Failure> {
        if is_fixed(name) {
            return Ok(Some(format!("Cannot write {name} — the platform keeps such settings files locked for security.")));
        }
        let root = app.projects.join(self.project.to_string());
        if told::is_tanstack(&root).await {
            let before = tokio::fs::read_to_string(root.join(name)).await.ok();
            if let Some(reason) = hijacks(name, content, before.as_deref()) {
                return Ok(Some(reason.into()));
            }
        }
        if let Some(error) = syntax_error(app, name, content).await {
            return Ok(Some(format!("Syntax error in {name}: {error}\nThe file was NOT written. Fix the syntax and try again.")));
        }
        if !regex!(r"\.(t|j)sx?$").is_match(name) {
            return Ok(None);
        }
        if reads_calls_itself(content) {
            return Ok(Some(told::OWN_AGENT.into()));
        }
        self.data(app, content).await
    }
}

/// Errors are found before the preview shows them.
async fn syntax_error(app: &App, name: &str, content: &str) -> Option<String> {
    if content.is_empty() || content.len() > MAX_CHECKED {
        return None;
    }
    let file = Path::new(name).file_name()?.to_str()?;
    match file.rsplit_once('.')?.1.to_lowercase().as_str() {
        // These may have comments.
        "json" if file.starts_with("tsconfig") || file.starts_with("jsconfig") => None,
        "json" => serde_json::from_str::<Value>(content).err().map(|error| format!("Invalid JSON: {error}")),
        "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" => {
            let asked = json!({ "name": file.to_lowercase(), "source": content });
            match apart::code(&app.program, "check", &asked).await {
                Ok(error) => error.as_str().map(str::to_owned),
                Err(error) => {
                    tracing::warn!("a file of the AI was not checked: {error}");
                    Some("It cannot be read. Perhaps it is nested too deeply.".into())
                }
            }
        }
        _ => None,
    }
}

/// The colors of shadcn need names in `@theme`, which AIs often forget. Then
/// everything that uses them is invisible.
pub fn with_colors(name: &str, css: String) -> String {
    const COLORS: [&str; 19] = [
        "background", "foreground", "card", "card-foreground", "popover", "popover-foreground", "primary",
        "primary-foreground", "secondary", "secondary-foreground", "muted", "muted-foreground", "accent",
        "accent-foreground", "destructive", "destructive-foreground", "border", "input", "ring",
    ];
    let import = regex!(r#"@import\s+["']tailwindcss["'];?[^\S\n]*\n?"#);
    if !regex!(r"(?i)(^|/)(index|globals|app|tailwind)\.css$").is_match(name)
        || !regex!(r":root\s*\{[^}]*?--foreground\s*:\s*\d").is_match(&css)
    {
        return css;
    }
    let Some(import) = import.find(&css) else { return css };
    let missing: Vec<_> = COLORS.iter().filter(|color| {
        let has = |name: &str| css.match_indices(name).any(|(at, _)| css[at + name.len()..].trim_start().starts_with(':'));
        has(&format!("--{color}")) && !has(&format!("--color-{color}"))
    }).map(|color| format!("  --color-{color}: hsl(var(--{color}));\n")).collect();
    if missing.is_empty() {
        return css;
    }
    let missing = missing.concat();
    let (at, text) = match regex!(r"@theme[^{;]*\{[^\S\n]*\n?").find(&css) {
        Some(theme) => (theme.end(), missing),
        None => (import.end(), format!("\n@theme {{\n{missing}}}\n")),
    };
    format!("{}{text}{}", &css[..at], &css[at..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_stay() {
        for name in ["vite.config.ts", "a/vite.config.cjs", "vite.config.platform.mjs", ".postcssrc.js", "next.config.mjs", ".npmrc"] {
            assert!(is_fixed(name), "{name}");
        }
        for name in ["src/config.ts", "vite.config.md", "src/next.tsx", "tsconfig.json"] {
            assert!(!is_fixed(name), "{name}");
        }
    }

    #[test]
    fn tanstack_keeps_its_start() {
        let shell = "<html><head><HeadContent /></head></html>";
        assert!(hijacks("src/main.tsx", "", None).is_some());
        assert!(hijacks("src/routes/__root.tsx", "<Outlet/>", Some(shell)).is_some());
        assert!(hijacks("src/routes/__root.tsx", shell, Some(shell)).is_none());
        assert!(hijacks("src/routes/__root.tsx", "<Outlet/>", None).is_none());
        assert!(hijacks("index.html", "<script src=/src/start.tsx>", None).is_none());
        assert!(hijacks("index.html", "<script src=/src/main.tsx>", None).is_some());
        assert!(hijacks("src/routes/a.tsx", "", None).is_none());
    }

    #[test]
    fn own_agents_are_found() {
        let own = "await ai.chat(x); doable.mcp.call(y); const t = s.match(/\\{.*\"tool\".*/); JSON.parse(t[0])";
        assert!(reads_calls_itself(own));
        assert!(reads_calls_itself("ai.chatSync(x); c.mcp.call(y); if (s.includes('[TOOL_CALL]')) {}"));
        assert!(!reads_calls_itself(&format!("{own}; runMcpAgent({{}})")));
        assert!(!reads_calls_itself("useEffect(() => { doable.mcp.call(y) })"));
        assert_eq!(tables("a.from('x').b.from(\"y_1\"); c.from(`x`); Array.from(z)"), ["x", "y_1"]);
    }

    #[test]
    fn colors_get_names() {
        let css = "@import \"tailwindcss\";\n:root { --background: 0 0% 100%; --foreground: 0 0% 9%; }\n";
        let fixed = with_colors("src/index.css", css.into());
        let theme = "@theme {\n  --color-background: hsl(var(--background));\n  --color-foreground: hsl(var(--foreground));\n}\n";
        assert_eq!(fixed, css.replace(";\n:root", &format!(";\n\n{theme}:root")));
        assert_eq!(with_colors("src/index.css", fixed.clone()), fixed);
        assert_eq!(with_colors("src/other.css", css.into()), css);
        let half = fixed.replace("  --color-foreground: hsl(var(--foreground));\n", "");
        assert_eq!(with_colors("index.css", half).matches("--color-foreground:").count(), 1);
    }
}
