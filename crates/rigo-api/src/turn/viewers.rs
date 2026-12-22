//! Files that a tool made: they come inside a page, as `data:` addresses, which is
//! too much to send to a browser. They become files with an address of their own,
//! and the page of the project shows them.

use std::{collections::HashMap, sync::LazyLock};

use base64::{Engine, prelude::BASE64_STANDARD};
use regex::Regex;
use serde_json::{Value, json};
use tokio::fs;
use uuid::Uuid;

use crate::{App, files, gemini::now};

static DATA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"data:([a-zA-Z0-9.+/-]+(?:;[^,;]+)*);base64,([A-Za-z0-9+/=]{500,})").expect("a constant")
});

/// The end and the start of the name for a kind of file.
fn name(kind: &str) -> (&'static str, &'static str) {
    const KINDS: [(&str, &str, &str); 7] = [
        ("presentationml", "pptx", "presentation"),
        ("spreadsheetml", "xlsx", "spreadsheet"),
        ("text/csv", "csv", "spreadsheet"),
        ("text/markdown", "md", "document"),
        ("html", "html", "document"),
        ("pdf", "pdf", "document"),
        ("png", "png", "image"),
    ];
    KINDS.iter().find(|(sign, ..)| kind.contains(sign)).map_or(("bin", "artifact"), |(_, end, start)| (end, start))
}

struct Made {
    end: &'static str,
    url: String,
    bytes: Vec<u8>,
}

/// The page for a project that shows what a builder made: by the address of the
/// builder's page.
fn viewer(builder: &str, made: &[Made]) -> Option<(String, &'static str)> {
    let find = |end: &str| made.iter().find(|made| made.end == end);
    if builder.contains("presentation-builder") {
        return Some((String::from_utf8_lossy(&find("html")?.bytes).into_owned(), "html"));
    }
    let (page, main, other, shown) = if builder.contains("pdf-builder/build") {
        (include_str!("viewers/pdf.html"), "pdf", "html", "pdf")
    } else if builder.contains("markdown-builder/build") {
        (include_str!("viewers/markdown.html"), "html", "md", "md")
    } else if builder.contains("spreadsheet-builder/build") {
        (include_str!("viewers/spreadsheet.html"), "xlsx", "csv", "xlsx")
    } else {
        return None;
    };
    static OTHER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"<a href="\{\{other\}\}".*?</a>"#).expect("a constant"));
    let page = page.replace("{{main}}", &find(main)?.url);
    let page = match find(other) {
        Some(other) => page.replace("{{other}}", &other.url),
        None => OTHER.replace(&page, "").into_owned(),
    };
    Some((page, shown))
}

/// Takes the files out of the page of a tool. What the browser has to know of them.
pub async fn take_out(app: &App, project: Uuid, resource: &mut Value) -> Vec<Value> {
    let builder = resource["uri"].as_str().unwrap_or_default().to_owned();
    let Some(page) = resource["text"].as_str() else { return Vec::new() };
    let mut made = Vec::<Made>::new();
    let mut shown = Vec::new();
    let mut known = HashMap::<&str, String>::new();
    let mut text = String::new();
    let mut seen = 0;
    for found in DATA.captures_iter(page) {
        let whole = found.get_match();
        let url = if let Some(url) = known.get(whole.as_str()) {
            url.clone()
        } else {
            let Ok(bytes) = BASE64_STANDARD.decode(&found[2]) else { continue };
            let (end, start) = name(&found[1]);
            let name = format!("{start}-{}.{end}", now());
            let stored = format!("{}-{name}", Uuid::new_v4());
            let written = async {
                fs::create_dir_all(&app.artifacts).await?;
                fs::write(app.artifacts.join(&stored), &bytes).await
            };
            if let Err(error) = written.await {
                tracing::warn!("a file of a tool was not kept: {error}");
                continue;
            }
            let url = format!("{}/artifacts/{stored}", app.mail.api.trim_end_matches('/'));
            shown.push(json!({ "url": url, "fileName": name, "mimeType": &found[1], "sizeBytes": bytes.len() }));
            made.push(Made { end, url: url.clone(), bytes });
            known.insert(whole.as_str(), url.clone());
            url
        };
        text.push_str(&page[seen..whole.start()]);
        text.push_str(&url);
        seen = whole.end();
    }
    if made.is_empty() {
        return shown;
    }
    text.push_str(&page[seen..]);
    if let Some((page, main)) = viewer(&builder, &made) {
        match files::write(&app.projects.join(project.to_string()), "index.html", &page) {
            Ok(()) => {
                if let Some(at) = made.iter().position(|made| made.end == main) {
                    shown[at]["projectPath"] = "index.html".into();
                }
                app.live.write(&project.to_string(), "index.html", &page).await;
            }
            Err(error) => tracing::warn!("project {project} does not show what a tool made: {error}"),
        }
    }
    resource["text"] = text.into();
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_shows_what_was_made() {
        let made = |end, url: &str| Made { end, url: url.into(), bytes: b"<h1>Deck</h1>".into() };
        let page = viewer("ui://spreadsheet-builder/build/1", &[made("xlsx", "/x"), made("csv", "/c")]).unwrap();
        assert!(page.0.contains(r#"<a href="/x" download>"#) && page.0.contains(r#"<a href="/c" "#));
        let page = viewer("ui://pdf-builder/build", &[made("pdf", "/p")]).unwrap().0;
        assert!(page.contains(r#"url: "/p""#) && !page.contains("{{") && !page.contains("HTML</a>"));
        assert_eq!(viewer("ui://presentation-builder/x", &[made("html", "/h")]).unwrap().0, "<h1>Deck</h1>");
        assert!(viewer("ui://markdown-builder/build", &[made("md", "/m")]).is_none());
        assert!(viewer("ui://other", &[made("html", "/h")]).is_none());
        assert_eq!(name("application/vnd.openxmlformats-officedocument.presentationml.presentation").0, "pptx");
    }
}
