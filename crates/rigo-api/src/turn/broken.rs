//! Whether the preview of a project shows an error, and what to tell the AI about it.

use std::sync::LazyLock;

use futures_util::{StreamExt, stream};
use regex::Regex;
use reqwest::{Client, redirect::Policy};
use serde_json::json;
use tokio::task::spawn_blocking;
use uuid::Uuid;

use super::told::{self, fill};
use crate::{
    Shared,
    http::Failure,
    limits::{MAX_PAGE, MAX_PROBED, MAX_PROBES, PROBE_TIMEOUT},
    routes::{previews, project_files::shown},
};

macro_rules! regex {
    ($text:expr) => {{
        static FOUND: LazyLock<Regex> = LazyLock::new(|| Regex::new($text).expect("a constant"));
        &*FOUND
    }};
}

/// Files that a preview begins with.
const FIRST: [&str; 5] = ["src/main.tsx", "src/App.tsx", "index.html", "src/index.tsx", "src/main.ts"];
const CODE: &str = "application/javascript";
const PAGE: &str = "text/html";

/// Packages of the platform are there a moment after the server has started.
fn is_about_platform(error: &str) -> bool {
    regex!(r"(?i)(failed to resolve import|cannot resolve|could not resolve)[^\n]*@doable/(data|sdk|ai)").is_match(error)
        || regex!(r"(?i)@doable/(data|sdk|ai)[^\n]*(is not (installed|resolved|exported)|cannot be resolved)").is_match(error)
}

/// The start of what a page says.
fn words(page: &str) -> String {
    let text = regex!(r"<[^>]+>").replace_all(page, " ");
    let mut short = String::new();
    for word in text.split_whitespace() {
        short.push_str(if short.is_empty() { "" } else { " " });
        short.push_str(word);
        if short.len() > 3200 {
            break;
        }
    }
    short.chars().take(800).collect()
}

/// The error that Vite shows on top of a page.
fn overlay(page: &str) -> Option<String> {
    const MARKS: [&str; 4] =
        ["vite-error-overlay", "pre class=\"message\"", "Internal Server Error", "504 (Outdated Optimize Dep)"];
    if !MARKS.iter().any(|mark| page.contains(mark)) {
        return None;
    }
    let inner = regex!(r#"(?s)<pre[^>]*class="message"[^>]*>(.*?)</pre>"#).captures(page)
        .or_else(|| regex!(r#"(?s)class="err-message"[^>]*>(.*?)</"#).captures(page));
    Some(inner.map_or_else(|| words(page), |found| found[1].trim().chars().take(800).collect()))
}

struct Preview {
    client: Client,
    base: String,
}

impl Preview {
    /// Whether it went well, and the page. Nothing if there is no answer: the server
    /// may just start again.
    async fn get(&self, path: &str, kind: &str) -> Option<(u16, String)> {
        let request = self.client.get(format!("{}/{path}", self.base)).header("accept", kind);
        let mut answer = request.send().await.ok()?;
        let status = answer.status().as_u16();
        let mut page = Vec::new();
        while let Some(part) = answer.chunk().await.ok()? {
            page.extend_from_slice(&part);
            if page.len() > MAX_PAGE {
                break;
            }
        }
        Some((status, String::from_utf8_lossy(&page).into_owned()))
    }

    async fn has(&self, path: &str) -> bool {
        self.get(path, CODE).await.is_some_and(|(status, _)| status < 300)
    }

    /// Errors that end by themselves are not for the AI, which would break something
    /// to be rid of them.
    async fn passes(&self, error: &str) -> bool {
        if regex!(r"(?i)virtual:tanstack-start-(dev-client|server)-entry|tanstack-start-dev-client-entry").is_match(error) {
            // It is still starting.
            return !self.has("@id/virtual:tanstack-start-dev-client-entry").await;
        }
        if !is_about_platform(error) {
            return false;
        }
        let named = ["data", "sdk"].into_iter().filter(|name| error.contains(&format!("@doable/{name}")));
        let mut there = false;
        for name in named {
            there = self.has(&format!("node_modules/@doable/{name}/src/index.ts")).await;
            if !there {
                break;
            }
        }
        there
    }

    async fn file(&self, name: &str) -> Option<String> {
        let kind = if name.ends_with(".html") { PAGE } else { CODE };
        let (status, page) = self.get(name, kind).await?;
        if status < 400 || self.passes(&page).await { None } else { Some(format!("Error in {name}: {}", words(&page))) }
    }

    async fn files(&self, names: Vec<String>) -> Option<String> {
        let asked = stream::iter(names).map(|name| async move { self.file(&name).await }).buffered(MAX_PROBES);
        let mut found = std::pin::pin!(asked.filter_map(async |error| error));
        found.next().await
    }

    async fn page(&self) -> Option<String> {
        let (status, page) = self.get("", PAGE).await?;
        if status < 400 {
            let error = overlay(&page)?;
            return (!self.passes(&error).await).then(|| format!("Preview page shows error overlay: {error}"));
        }
        (!self.passes(&page).await).then(|| format!("Preview page returned {status}: {}", words(&page)))
    }
}

/// The error, if there is one.
pub async fn find(app: &Shared, project: Uuid) -> Result<Option<String>, Failure> {
    static CLIENT: LazyLock<Client> = LazyLock::new(|| {
        let client = Client::builder().no_proxy().timeout(PROBE_TIMEOUT).redirect(Policy::limited(3));
        client.build().expect("it has no settings that can be wrong")
    });
    let Some(address) = app.previews.find(project).map(|place| place.url) else { return Ok(None) };
    let preview = Preview { client: CLIENT.clone(), base: format!("{address}/preview/{project}") };
    let root = app.projects.join(project.to_string());
    let names: Vec<_> = spawn_blocking(move || shown(&root).map(|file| file.name).collect()).await?;

    let (mut first, mut others) = (Vec::new(), Vec::new());
    for name in names {
        if FIRST.contains(&name.as_str()) {
            first.push(name);
        } else if name.starts_with("src/") && regex!(r"\.(tsx?|jsx?|mjs)$").is_match(&name) && !name.ends_with(".d.ts") {
            others.push(name);
        }
    }
    // A page without code of the project: what is left in `src` is not shown.
    let mut alone = false;
    if first.iter().any(|name| name == "index.html")
        && let Some((..400, page)) = preview.get("index.html", PAGE).await
    {
        alone = !regex!(r#"(?i)src=["']/?[^"']*src/(main|index|start)\.[tj]sx?[^"']*["']"#).is_match(&page);
    }
    if alone {
        first.retain(|name| name == "index.html");
        others.clear();
    }
    others.sort();
    others.truncate(MAX_PROBED);
    // Vite reads a file only when it is asked for.
    first.extend(others);
    if let Some(error) = preview.files(first).await {
        return Ok(Some(error));
    }
    if let Some(error) = preview.page().await {
        return Ok(Some(error));
    }
    if alone {
        return Ok(None);
    }
    // Some errors are only seen when the page runs.
    let asked = json!({ "do": "probe", "project": project.to_string(), "url": format!("{}/", preview.base) });
    let found = previews::node(app, asked).await?;
    let Some(error) = found["message"].as_str() else { return Ok(None) };
    if preview.passes(error).await {
        return Ok(None);
    }
    Ok(Some(if found["kind"] == "overlay" { format!("Preview page shows error overlay: {error}") } else { error.to_owned() }))
}

/// What to tell the AI, with what it often does wrong about such an error.
pub fn tell(error: &str) -> String {
    let mut notes = String::new();
    if is_about_platform(error) {
        notes += told::BROKEN_DOABLE;
    }
    if regex!(r#"(?i)(failed to resolve import|(cannot|could not) resolve)\s+["']\.\.?/"#).is_match(error) {
        notes += told::BROKEN_RELATIVE;
    }
    if let Some(found) = regex!(r#"(?is)lucide-react.*?does not provide an export named ['"]?([a-z0-9_]+)"#).captures(error) {
        notes += &fill(told::BROKEN_ICON, &[("icon", &found[1])]);
    }
    fill(told::BROKEN, &[("error", error), ("notes", &notes)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_are_read_from_pages() {
        assert_eq!(overlay("<p>all is well</p>"), None);
        assert_eq!(overlay("<vite-error-overlay><pre id=a class=\"message\"> no\nx </pre>").as_deref(), Some("no\nx"));
        assert_eq!(overlay("<h1>Internal Server Error</h1>\n<p>x").as_deref(), Some("Internal Server Error x"));
        assert_eq!(words(&"é ".repeat(5000)).chars().count(), 800);
    }

    #[test]
    fn the_ai_is_told_what_not_to_do() {
        let has = |error: &str| ["PRE-LINKED", "RELATIVE import", "lucide-react icon"].map(|word| tell(error).contains(word));
        assert_eq!(has("ReferenceError: x"), [false; 3]);
        assert_eq!(has("Failed to resolve import \"@doable/data\" from x"), [true, false, false]);
        assert_eq!(has("Failed to resolve import \"../lib/x\""), [false, true, false]);
        assert_eq!(has("'/x/lucide-react.js' does not provide an export named 'ChatCircle'"), [false, false, true]);
        assert!(tell("a {{notes}}").contains("a {{notes}}") && tell("does").starts_with("URGENT"));
    }
}
