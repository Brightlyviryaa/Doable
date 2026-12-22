//! What a page gets on its way to the browser: scripts that connect it with the
//! editor, added while it streams.

use std::{collections::VecDeque, sync::LazyLock};

use regex::bytes::{Captures, Regex};
use uuid::Uuid;

use super::start::RESTARTING;
use crate::{limits::MAX_SEARCHED_PAGE, routes::tracker};

pub const WAITING: &str = include_str!("assets/retry.html");
pub const EDITOR: &str = include_str!("assets/visual-edit.js");
const INSTALLING: &str = include_str!("assets/installing.html");
const FIRST: &str = include_str!("assets/head.html");
const CONNECT: &str = include_str!("assets/connector.html");
const ERRORS: &str = include_str!("assets/errors.html");

/// Says that something is installed, and asks again after a while.
pub fn installing(what: &str) -> String {
    let what = what.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;");
    let [title, header, line] = if what == RESTARTING {
        [what, "Restarting preview".into(), "<code>dev server</code>".into()]
    } else {
        [format!("Installing {what}…"), "Installing dependency".into(), format!("<code>npm install {what}</code>")]
    };
    INSTALLING.replace("{title}", &title).replace("{header}", &header).replace("{line}", &line)
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a constant")
}

static HEAD: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)<head(?:\s[^>]*)?>"));
static HEAD_END: LazyLock<Regex> = LazyLock::new(|| regex("(?i)</head>"));
static BODY: LazyLock<Regex> = LazyLock::new(|| regex("(?i)<body[^>]*>"));
static BODY_END: LazyLock<Regex> = LazyLock::new(|| regex("(?i)</body>"));
/// The first script of an app with TanStack Start. As `async`, it can run
/// before what it needs is there, and the page stays empty.
static ENTRY: LazyLock<Regex> = LazyLock::new(|| {
    regex(r#"(?i)<script\b[^>]*\bsrc="[^"]*virtual:tanstack-start-(?:dev-client|server)-entry[^"]*"[^>]*>"#)
});
static ASYNC: LazyLock<Regex> = LazyLock::new(|| regex(r#"(?i)\s+async(?:="[^"]*")?"#));

/// Where something is added: before or after the first of these that is there.
struct Step {
    places: Vec<(&'static Regex, bool)>,
    text: String,
    entry: bool,
}

pub struct Additions {
    steps: VecDeque<Step>,
    waiting: Vec<u8>,
}

impl Additions {
    pub fn new(project: Uuid) -> Self {
        let id = project.to_string();
        let script = |code: &str| format!("<script>{code}</script>");
        let about = format!("<meta name=\"doable-project-id\" content=\"{id}\">{}", script(&tracker()));
        let steps = [
            Step { places: vec![(&HEAD, false), (&BODY, true)], text: FIRST.replace("__PROJECT__", &id), entry: false },
            Step { places: vec![(&HEAD_END, true), (&BODY, true)], text: format!("{CONNECT}{ERRORS}{about}"), entry: true },
            Step { places: vec![(&BODY_END, true)], text: script(EDITOR), entry: true },
        ];
        Self { steps: steps.into(), waiting: Vec::new() }
    }

    /// Takes a part of the page, and gives what can go on.
    pub fn add(&mut self, part: &[u8]) -> Vec<u8> {
        self.waiting.extend_from_slice(part);
        self.go(false)
    }

    /// What is left. Without a place for it, what is added goes to the end.
    pub fn end(&mut self) -> Vec<u8> {
        self.go(true)
    }

    fn go(&mut self, ended: bool) -> Vec<u8> {
        let mut out = Vec::new();
        while let Some(step) = self.steps.front() {
            let place = step.places.iter().find_map(|(place, before)| {
                place.find(&self.waiting).map(|found| if *before { found.start() } else { found.end() })
            });
            let end = match place {
                Some(place) => place,
                None if ended || self.waiting.len() >= MAX_SEARCHED_PAGE => self.waiting.len(),
                None => return out,
            };
            let before: Vec<_> = self.waiting.drain(..end).collect();
            if step.entry {
                out.extend_from_slice(&ENTRY.replace_all(&before, |tag: &Captures<'_>| ASYNC.replace(&tag[0], &b""[..]).into_owned()));
            } else {
                out.extend_from_slice(&before);
            }
            out.extend_from_slice(step.text.as_bytes());
            self.steps.pop_front();
        }
        out.append(&mut self.waiting);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn whole(page: &str, size: usize) -> String {
        let mut additions = Additions::new(Uuid::nil());
        let mut out = Vec::new();
        for part in page.as_bytes().chunks(size) {
            out.extend(additions.add(part));
        }
        out.extend(additions.end());
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn scripts_are_added_in_their_places() {
        let page = "<!doctype html><html><HEAD lang='é'><title>é</title></head><body class=a><p>x</p>\
            <script type=\"module\" async=\"\" src=\"/@id/virtual:tanstack-start-dev-client-entry\"></script></body></html>";
        let done = whole(page, 7);
        assert_eq!(done, whole(page, 1000));
        let at = |text: &str| done.find(text).unwrap_or_else(|| panic!("no {text}"));
        assert!(at("<HEAD lang='é'>") < at("@react-refresh") && at("@react-refresh") < at("<title>"));
        assert!(at("doable-project-id") < at("</head><body") && at("<p>x</p>") < done.rfind("</body>").unwrap());
        assert!(done.contains("<script type=\"module\" src=\"/@id/virtual"));
        assert!(!done.contains("__PROJECT__") && !done.contains("{{API_URL}}"));
        let bare = whole("just text", 3);
        assert!(bare.starts_with("just text<script") && bare.contains("doable-project-id"));
        let long = whole(&"x".repeat(3 * MAX_SEARCHED_PAGE), 4096);
        assert!(long.contains("doable-project-id"));
    }

    #[test]
    fn names_are_text() {
        assert!(installing("<a>").contains("npm install &lt;a&gt;"));
        assert!(installing(RESTARTING).contains("<h1>Restarting preview</h1>"));
    }
}
