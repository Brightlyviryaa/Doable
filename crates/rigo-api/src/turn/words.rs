//! What people read about the work of the AI, in words that are not those of
//! programmers, and without the folders of this server.

use std::{borrow::Cow, sync::LazyLock};

use regex::{Regex, RegexSet};
use serde_json::{Map, Value, json};

/// Longer phrases come before those that they contain.
const PLAINER: [(&str, &str); 57] = [
    (r"(?i)\bSQL\s+migration(?:s)?\b", "database update"),
    (r"(?i)\bSQL\s+schema\b", "data structure"),
    (r"(?i)\bSQL\s+quer(?:y|ies)\b", "data request"),
    (r"(?i)\bSQL\s+table(?:s)?\b", "data table"),
    (r"(?i)\bSQL\s+column(?:s)?\b", "data field"),
    (r"(?i)\brun(?:ning)?\s+(?:the\s+)?migration(?:s)?\b", "updating the database"),
    (r"(?i)\bmigration\s+file(?:s)?\b", "database update"),
    (r"(?i)\bschema\s+migration(?:s)?\b", "database update"),
    (r"(?i)\bRow[- ]Level\s+Security\b", "data protection rules"),
    (r"(?i)\bRLS\s+polic(?:y|ies)\b", "data protection rules"),
    (r"(?i)\bforeign\s+keys\b", "data links"),
    (r"(?i)\bforeign\s+key\b", "data link"),
    (r"(?i)\bprimary\s+key\b", "unique identifier"),
    (r"(?i)\bPostgreSQL\s+database\b", "database"),
    (r"(?i)\bPostgres\s+database\b", "database"),
    (r"(?i)\bPostgreSQL\b", "database"),
    (r"(?i)\bPostgres\b", "database"),
    (r"\bSQL\b", "database"),
    (r"\bCRUD\b", "create, read, update, delete"),
    (r"(?i)\bVite\s+build\b", "app build"),
    (r"(?i)\bVite\s+dev\s+server\b", "live preview server"),
    (r"(?i)\bnpx\s+vite\b", "build tool"),
    (r"\bnode_modules\b", "dependencies"),
    (r"\bpackage\.json\b", "project configuration"),
    (r"\btsconfig\.json\b", "project settings"),
    (r"\btailwind\.config\b", "style settings"),
    (r"\bvite\.config\b", "build settings"),
    (r"(?i)\bdevDependenc(?:y|ies)\b", "development tools"),
    (r"(?i)\b(?:run\s+)?npm\s+install\b", "install packages"),
    (r"(?i)\b(?:run\s+)?pnpm\s+add\b", "install packages"),
    (r"(?i)\b(?:run\s+)?yarn\s+add\b", "install packages"),
    (r"(?i)\bJWT\s+token(?:s)?\b", "login session"),
    (r"\bJWT\b", "authentication"),
    (r"(?i)\bOAuth\s+2\.0\b", "secure sign-in"),
    (r"(?i)\bOAuth\b", "secure sign-in"),
    (r"(?i)\bBearer\s+token\b", "access token"),
    (r"(?i)\bCORS\s+(?:policy|config(?:uration)?|headers?)\b", "security settings"),
    (r"\bCORS\b", "cross-origin security"),
    (r"(?i)\bmiddleware\b", "security layer"),
    (r"(?i)\bAPI\s+endpoints\b", "connection points"),
    (r"(?i)\bAPI\s+endpoint\b", "connection point"),
    (r"(?i)\bREST\s+API\b", "web service"),
    (r"(?i)\bGraphQL\b", "data query layer"),
    (r"(?i)\bedge\s+functions\b", "server functions"),
    (r"(?i)\bedge\s+function\b", "server function"),
    (r"(?i)\bserverless\s+functions\b", "server functions"),
    (r"(?i)\bserverless\s+function\b", "server function"),
    (r"(?i)\bwebhooks\b", "automated notifications"),
    (r"(?i)\bwebhook\b", "automated notification"),
    (r"(?i)\.tsx\s+files\b", "components"),
    (r"(?i)\.tsx\s+file\b", "component"),
    (r"(?i)\.ts\s+files\b", "modules"),
    (r"(?i)\.ts\s+file\b", "module"),
    (r"(?i)\.css\s+files\b", "stylesheets"),
    (r"(?i)\.css\s+file\b", "stylesheet"),
    (r"(?i)\.jsx\s+files\b", "components"),
    (r"(?i)\.jsx\s+file\b", "component"),
];

static PLAIN: LazyLock<(RegexSet, Vec<Regex>)> = LazyLock::new(|| {
    let set = RegexSet::new(PLAINER.map(|(pattern, _)| pattern)).expect("valid patterns");
    (set, PLAINER.iter().map(|(pattern, _)| pattern_of(pattern)).collect())
});

fn pattern_of(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid pattern")
}

macro_rules! patterns {
    ($($name:ident = $pattern:expr;)*) => {
        $(static $name: LazyLock<Regex> = LazyLock::new(|| pattern_of($pattern));)*
    };
}

patterns! {
    PROJECT = r#"(?i)(?:[a-z]:)?(?:[\\/][^\s:,)"'`]+)?[\\/]projects[\\/][a-f0-9-]+[\\/]"#;
    INSTALLED = r"(?:/[A-Za-z0-9_.-]+)+/doable/";
    MARKS = r"(?i)</?think>|<\|?channel\|?>(?:thought)?|</?rationale>|</?answer>";
    DATABASE = r"\bnpx\s+mcp-supabase\s+execute-sql\b";
    STATEMENT = r"(?i)CREATE\s+TABLE|ALTER\s+TABLE|INSERT|UPDATE|DELETE|SELECT|DROP|CREATE\s+INDEX";
    TOOL = r"\bnpx\s+(?:mcp-|@)\S+\s+";
    FIND = r#"\bfind\s+/(?:\S+\s)?.*-name\s+["']?([^"'\s]+)"#;
    FIND_ANY = r"\bfind\s+/(?:\S+\s)?";
    NOISE = r"\s*2>/dev/null|\s*2>&1|\s*\|\s*(?:head|tail)\s+-\d+";
    SPACES = r"\s{2,}";
}

/// Leaves names of files as they are in the project.
pub fn local(text: &str) -> Cow<'_, str> {
    if !text.contains(['/', '\\']) {
        return text.into();
    }
    let text = PROJECT.replace_all(text, "");
    INSTALLED.replace_all(&text, "").into_owned().into()
}

/// What the AI says, as people read it.
pub fn clean(text: &str) -> String {
    let text = MARKS.replace_all(text, "");
    let mut text = local(&text).into_owned();
    let (set, patterns) = &*PLAIN;
    for found in set.matches(&text) {
        if let Cow::Owned(plain) = patterns[found].replace_all(&text, PLAINER[found].1) {
            text = plain;
        }
    }
    text
}

fn cut(text: &str, most: usize, end: &str) -> String {
    if text.chars().count() <= most {
        return text.to_owned();
    }
    text.chars().take(most - 3).collect::<String>() + end
}

fn command(text: &str) -> String {
    let text = local(text);
    if DATABASE.is_match(&text) {
        let statement = STATEMENT.find(&text).map(|found| found.as_str().to_lowercase()).unwrap_or_default();
        let what = [
            ("create", "Setting up database table"),
            ("alter", "Updating database schema"),
            ("insert", "Adding data to database"),
            ("select", "Querying database"),
            ("drop", "Removing database table"),
        ];
        let what = what.iter().find(|(start, _)| statement.starts_with(start));
        return what.map_or("Running database operation", |(_, what)| what).to_owned();
    }
    let text = TOOL.replace_all(&text, "");
    if let Some(found) = FIND.captures(&text) {
        return format!("Searching for {}", &found[1]);
    }
    let text = FIND_ANY.replace_all(&text, "find . ");
    let text = NOISE.replace_all(&text, "");
    SPACES.replace_all(&text, " ").trim().to_owned()
}

/// The first of some arguments that is a text.
pub fn text_of<'a>(arguments: &'a Value, names: &[&str]) -> Option<&'a str> {
    names.iter().find_map(|name| arguments[*name].as_str())
}

/// The file that a tool is about.
pub fn file_of(arguments: &Value) -> Option<&str> {
    text_of(arguments, &["path", "filePath", "file", "target"])
}

fn last(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// `ProductCard` for `src/components/ProductCard.tsx`.
fn short(path: &str) -> &str {
    let name = last(path);
    let ends = [".tsx", ".ts", ".jsx", ".js", ".css", ".json", ".md", ".html"];
    ends.iter().find_map(|end| name.strip_suffix(end)).unwrap_or(name)
}

/// Which part of a project a file is.
fn part(path: &str) -> &'static str {
    let path = path.to_lowercase();
    let has = |part: &str| path.contains(part);
    if has("/pages/") || has("/app/") {
        "page"
    } else if has("/components/ui/") {
        "UI element"
    } else if has("/components/") {
        "component"
    } else if has("/hooks/") {
        "feature"
    } else if has("/lib/") || has("/utils/") {
        "utility"
    } else if has("/styles/") || path.ends_with(".css") {
        "styles"
    } else if has("layout") {
        "layout"
    } else if has("config") || has("tailwind") || path.ends_with(".json") {
        "configuration"
    } else if path.ends_with(".md") {
        "documentation"
    } else {
        "file"
    }
}

fn capital(word: &str) -> String {
    let mut letters = word.chars();
    letters.next().map(|first| first.to_uppercase().chain(letters).collect()).unwrap_or_default()
}

/// The packages that a tool is to install.
pub fn packages(arguments: &Value) -> Vec<String> {
    match &arguments["packages"] {
        Value::Array(names) => names.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
        Value::String(names) => {
            names.split([' ', '\n', '\t', ',']).filter(|name| !name.is_empty()).map(str::to_owned).collect()
        }
        _ => Vec::new(),
    }
}

/// What a tool is doing.
pub fn doing(tool: &str, arguments: &Value) -> String {
    match tool {
        "report_intent" => return "Planning".into(),
        "create_plan" => return "Creating plan".into(),
        "mark_step_complete" => return "Tracking progress".into(),
        _ => {}
    }
    let lower = tool.to_lowercase();
    let is = |words: &[&str]| words.iter().any(|word| lower.contains(word));
    let path = text_of(arguments, &["path", "filePath", "file"]).unwrap_or_default();
    let name = short(path);
    let running = || format!("Running {tool}");
    let about = |text: String| if name.is_empty() { running() } else { text };
    if is(&["bash", "shell", "cmd", "exec", "run", "terminal", "command"]) {
        let given = ["command", "cmd"].iter().find_map(|name| arguments.get(name).filter(|value| !value.is_null()));
        let given = given.and_then(Value::as_str).map(str::trim).filter(|text| !text.is_empty());
        let any = || arguments.as_object()?.values().filter_map(Value::as_str).map(str::trim).find(|text| !text.is_empty());
        return match given.or_else(any) {
            Some(text) => format!("Running: {}", cut(&command(text), 80, "...")),
            None => "Running command".into(),
        };
    }
    if is(&["create", "write"]) {
        return about(format!("Building your {} \u{2014} {name}", part(path)));
    }
    if is(&["edit", "update", "patch"]) {
        return about(format!("Refining {name}"));
    }
    if is(&["read"]) {
        return about(format!("Reviewing {name}"));
    }
    if is(&["search"]) {
        let pattern = arguments["pattern"].as_str().filter(|pattern| !pattern.is_empty());
        return pattern.map_or_else(running, |pattern| format!("Searching for \"{pattern}\""));
    }
    if is(&["install", "package"]) {
        let names = packages(arguments);
        if names.is_empty() {
            return "Adding new capabilities".into();
        }
        return format!("Adding {} to your toolkit", names[..names.len().min(2)].join(" & "));
    }
    if is(&["delete", "remove"]) {
        return about(format!("Cleaning up {name}"));
    }
    if lower == "build_deck" {
        return "Rendering your slide deck".into();
    }
    // mcp_<server>_<verb>_<what>
    let Some(rest) = lower.strip_prefix("mcp_").map(|_| &tool[4..]) else { return running() };
    const VERBS: [&str; 14] = [
        "get", "list", "search", "create", "update", "delete", "query", "manage", "run", "download", "cancel", "save",
        "new", "release",
    ];
    let parts: Vec<_> = rest.split('_').collect();
    let words = |parts: &[&str]| parts.iter().map(|part| capital(part)).collect::<Vec<_>>().join(" ");
    match parts.iter().position(|part| VERBS.contains(&&*part.to_lowercase())) {
        Some(at) if at > 0 => format!("{} ({})", words(&parts[at..]), words(&parts[..at])),
        _ => words(&parts),
    }
}

/// How it went.
pub fn done(tool: &str, success: bool) -> &'static str {
    let lower = tool.to_lowercase();
    let is = |words: &[&str]| words.iter().any(|word| lower.contains(word));
    if !success {
        return if is(&["build"]) {
            "Build ran into an issue \u{2014} working on a fix"
        } else if is(&["install"]) {
            "Had trouble adding that package"
        } else {
            "Hit a snag \u{2014} figuring it out"
        };
    }
    let said: [(&[&str], &str); 9] = [
        (&["create", "write"], "Added to your project"),
        (&["edit", "update", "patch"], "Changes applied"),
        (&["read"], "Got it"),
        (&["list"], "Project mapped out"),
        (&["search"], "Search complete"),
        (&["install", "package"], "Ready to use"),
        (&["build"], "Build complete"),
        (&["delete", "remove"], "Cleaned up"),
        (&["deploy"], "Live and ready"),
    ];
    said.iter().find(|(words, _)| is(words)).map_or("Done", |(_, said)| said)
}

/// The tools of a message, as the editor lists them when it is opened again.
pub fn actions(calls: &[(String, Value)], message: &str) -> Vec<Value> {
    calls.iter().enumerate().map(|(number, (tool, arguments))| {
        let path = text_of(arguments, &["path", "filePath", "file"]);
        let mut action = Map::new();
        action.insert("id".into(), format!("hist-{message}-{number}").into());
        action.insert("toolName".into(), tool.as_str().into());
        action.insert("description".into(), describe(tool, arguments, path.map_or("", last)).into());
        action.insert("isExpanded".into(), false.into());
        action.insert("isBookmarked".into(), false.into());
        if let Some(path) = path {
            action.insert("filePath".into(), path.into());
        }
        action.insert("status".into(), "completed".into());
        json!(action)
    }).collect()
}

fn describe(tool: &str, arguments: &Value, file: &str) -> String {
    let lower = tool.to_lowercase();
    let is = |words: &[&str]| words.iter().any(|word| lower.contains(word));
    let about = |verb: &str| format!("{verb} {}", if file.is_empty() { "file" } else { file });
    if is(&["bash", "shell", "cmd", "exec", "run_command", "terminal"]) {
        let text = text_of(arguments, &["command", "cmd", "input"]).map(str::trim).unwrap_or_default();
        return if text.is_empty() { "Running command".into() } else { format!("$ {}", cut(text, 80, "\u{2026}")) };
    }
    let verbs: [(&[&str], &str); 5] = [
        (&["create", "write"], "Creating"),
        (&["edit", "update", "patch"], "Updating"),
        (&["delete", "remove"], "Removing"),
        (&["rename"], "Renaming"),
        (&["read"], "Reading"),
    ];
    if let Some((_, verb)) = verbs.iter().find(|(words, _)| is(words)) {
        return about(verb);
    }
    if is(&["list", "glob"]) {
        return "Scanning project structure".into();
    }
    if is(&["install", "package"]) {
        let names = text_of(arguments, &["packages", "name"]).unwrap_or_default();
        let first = names.split_whitespace().next();
        return first.map_or_else(|| "Installing packages".into(), |first| format!("Installing {first}"));
    }
    if is(&["deploy"]) {
        return "Deploying preview".into();
    }
    let name = tool.replace(['_', '-'], " ");
    if name.trim().is_empty() { "Tool action".into() } else { name.trim().to_owned() }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the original said, which `words.json` keeps.
    #[test]
    fn the_same_as_before() {
        let cases: Value = serde_json::from_str(include_str!("words.json")).unwrap();
        let list = |name: &str| cases[name].as_array().unwrap().clone();
        for case in list("clean") {
            assert_eq!(clean(case[0].as_str().unwrap()), case[1], "{case}");
        }
        for case in list("doing") {
            let tool = case[0].as_str().unwrap();
            assert_eq!(doing(tool, &case[1]), case[2], "{case}");
            assert_eq!(done(tool, true), case[3], "{case}");
            assert_eq!(done(tool, false), case[4], "{case}");
            assert_eq!(actions(&[(tool.into(), case[1].clone())], "m")[0], case[5], "{case}");
        }
    }
}
