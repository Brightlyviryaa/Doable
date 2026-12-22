//! What the servers and builds of projects say, without secrets, for those who
//! have a project open. The last events of each project are kept.

use std::{
    borrow::Cow,
    collections::{HashMap, VecDeque},
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

use parking_lot::Mutex as Lock;
use regex::{Captures, Regex};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    sync::broadcast,
    time::sleep,
};
use uuid::Uuid;

use crate::{
    Shared,
    limits::{MAX_EVENT_PROJECTS, MAX_EVENTS, MAX_EVENTS_BEHIND, MAX_FILTERS, MAX_LINE},
    params,
};

struct Told {
    next: u64,
    /// By their number, and whether one is only a part of a log.
    kept: VecDeque<(u64, bool, Arc<str>)>,
    live: broadcast::Sender<Arc<str>>,
    last: Instant,
}

#[derive(Default)]
pub struct Events(Lock<HashMap<Uuid, Told>>);

/// Events that were already, and those that come.
pub type Following = (Vec<Arc<str>>, broadcast::Receiver<Arc<str>>);

impl Events {
    fn with<T>(&self, project: Uuid, work: impl FnOnce(&mut Told) -> T) -> T {
        let mut all = self.0.lock();
        if all.len() >= MAX_EVENT_PROJECTS && !all.contains_key(&project) {
            // The one that said nothing for longest, better one that nobody follows.
            let oldest = all.iter().min_by_key(|(_, told)| (told.live.receiver_count() > 0, told.last)).map(|(id, _)| *id);
            all.remove(&oldest.unwrap_or_default());
        }
        let new = || Told { next: 1, kept: VecDeque::new(), live: broadcast::channel(MAX_EVENTS_BEHIND).0, last: Instant::now() };
        work(all.entry(project).or_insert_with(new))
    }

    pub fn tell(&self, project: Uuid, kind: &str, data: Value) {
        self.with(project, |told| {
            let number = told.next;
            let now = chrono::Utc::now().timestamp_millis();
            let event: Arc<str> = json!({ "type": kind, "data": data, "seq": number, "ts": now }).to_string().into();
            if told.kept.len() >= MAX_EVENTS {
                // Rather a part of a log than an error.
                let log = told.kept.iter().position(|(_, is_log, _)| *is_log);
                told.kept.remove(log.unwrap_or(0));
            }
            told.kept.push_back((number, matches!(kind, "build_log" | "build_progress"), event.clone()));
            told.next += 1;
            told.last = Instant::now();
            // Nobody has to listen.
            let _ = told.live.send(event);
        });
    }

    /// Those after a number, if one is given, and all that come. Who is too slow
    /// misses some.
    pub fn follow(&self, project: Uuid, after: Option<u64>) -> Following {
        self.with(project, |told| {
            let past = after.map(|after| told.kept.iter().filter(|(number, ..)| *number > after).map(|(.., event)| event.clone()).collect());
            (past.unwrap_or_default(), told.live.subscribe())
        })
    }

    pub fn forget(&self, project: Uuid) {
        self.0.lock().remove(&project);
    }
}

fn pattern(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a constant")
}

/// What looks like a secret, by its form.
static SHAPES: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
    [
        (r"[A-Za-z0-9._%+\-]+@[A-Za-z0-9.\-]+\.[A-Za-z]{2,}", "<REDACTED:email>"),
        (r"\b(?:AKIA|ASIA|AGPA|AIDA|AROA|AIPA|ANPA|ANVA|ASCA)[0-9A-Z]{16}\b", "<REDACTED:aws-key>"),
        (r"\bgh[pousr]_[A-Za-z0-9]{36,255}\b", "<REDACTED:github-token>"),
        (r"\bgithub_pat_[A-Za-z0-9_]{82}\b", "<REDACTED:github-pat>"),
        (r"\bsbp_[a-z0-9]{40}\b", "<REDACTED:supabase-key>"),
        (r"\bxox[abprs]-[A-Za-z0-9-]{10,}\b", "<REDACTED:slack-token>"),
        (r"\b(?:sk|pk|rk)_(?:test|live)_[A-Za-z0-9]{20,}\b", "<REDACTED:stripe-key>"),
        (r"\beyJ[A-Za-z0-9_\-]{8,}\.eyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}\b", "<REDACTED:jwt>"),
        (r"\bsk-ant-[A-Za-z0-9_\-]{20,}\b", "<REDACTED:anthropic-key>"),
        (r"\bsk-(?:proj-)?[A-Za-z0-9]{20,}\b", "<REDACTED:openai-key>"),
    ]
    .map(|(shape, instead)| (pattern(shape), instead))
    .into()
});
static WORD: LazyLock<Regex> = LazyLock::new(|| pattern(r"\b[A-Za-z0-9_\-+/=]{32,256}\b"));
/// Folders of people on the server.
static HOMES: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"/home/[^/\s]+/[^\s)]*|(?i:[A-Z]:\\Users\\[^\\]+\\[^\s)]*)|/root/[^\s)]*|/Users/[^/\s]+/[^\s)]*")
});
static URL: LazyLock<Regex> = LazyLock::new(|| pattern(r"\b(https?://)([^\s/?#)]+)(/[^\s?#)]*)?(\?[^\s)]*)?"));
static COLORS: LazyLock<Regex> = LazyLock::new(|| pattern(r"\x1b\[[0-9;?]*[A-Za-z]"));

pub fn without_colors(text: &str) -> Cow<'_, str> {
    COLORS.replace_all(text, "")
}

/// Whether the letters of a word are in no order, as in a key.
fn is_random(word: &str) -> bool {
    let mut counts = [0_u32; 256];
    word.bytes().for_each(|byte| counts[usize::from(byte)] += 1);
    let length = word.len() as f64;
    let bits = |count: u32| f64::from(count) / length * (f64::from(count) / length).log2();
    -counts.into_iter().filter(|count| *count > 0).map(bits).sum::<f64>() > 4.0
}

enum Own {
    /// Leaves out the line.
    Drop(fancy_regex::Regex),
    Replace(fancy_regex::Regex, String),
}

/// What is left out of the lines of a project.
pub struct Filter {
    secrets: Vec<String>,
    folder: Regex,
    people: Option<Regex>,
    /// What the workspace wants, last.
    own: Vec<Own>,
}

fn own(row: &Value) -> Option<Own> {
    let asked = row["config"]["pattern"].as_str().filter(|pattern| !pattern.is_empty())?;
    let found = match fancy_regex::RegexBuilder::new(asked).backtrack_limit(100_000).build() {
        Ok(found) => found,
        Err(error) => {
            tracing::warn!("the log filter {} is not used: {error}", row["id"]);
            return None;
        }
    };
    Some(match row["filter_id"].as_str()? {
        "drop-pattern" => Own::Drop(found),
        "deny-pattern" => Own::Replace(found, row["config"]["token"].as_str().unwrap_or("<REDACTED:custom>").into()),
        _ => return None,
    })
}

impl Filter {
    pub async fn read(app: &Shared, workspace: &str, folder: &str, secrets: impl Iterator<Item = String>) -> Self {
        const QUERY: &str = "
            SELECT id, filter_id, config FROM workspace_log_filters WHERE workspace_id = $1 AND enabled ORDER BY id LIMIT $2";
        let rows = app.db.all(QUERY, params![workspace, MAX_FILTERS]).await.unwrap_or_else(|error| {
            tracing::warn!("the log filters of a workspace cannot be read: {error:#}");
            Vec::new()
        });
        Self::new(folder, secrets, rows.iter().filter_map(own).collect())
    }

    fn new(folder: &str, secrets: impl Iterator<Item = String>, own: Vec<Own>) -> Self {
        let mut secrets: Vec<_> = secrets.filter(|secret| secret.len() >= 4).collect();
        // One may be a part of another.
        secrets.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
        let people = ["USER", "USERNAME"].iter().filter_map(|name| std::env::var(name).ok()).filter(|name| name.len() >= 3);
        let people: Vec<_> = people.map(|name| regex::escape(&name)).collect();
        Self {
            secrets,
            folder: pattern(&format!(r"{}[/\\]?", regex::escape(folder))),
            people: (!people.is_empty()).then(|| pattern(&format!(r"\b(?:{})\b", people.join("|")))),
            own,
        }
    }

    /// Nothing when nobody should see it.
    pub fn apply(&self, line: &str) -> Option<String> {
        let mut text = line.to_owned();
        let mut change = |changed: &dyn Fn(&str) -> String| text = changed(&text);
        if line.len() > MAX_LINE {
            let end = (0..=MAX_LINE).rev().find(|end| line.is_char_boundary(*end)).unwrap_or(0);
            change(&|_| format!("{}<TRUNC:+{}>", &line[..end], line.len() - end));
        }
        for secret in &self.secrets {
            change(&|text| text.replace(secret, "<REDACTED:env>"));
        }
        for (shape, instead) in SHAPES.iter() {
            change(&|text| shape.replace_all(text, *instead).into_owned());
        }
        change(&|text| {
            let word = |found: &Captures<'_>| {
                let word = &found[0];
                if !word.contains('/') && is_random(word) { "<REDACTED:high-entropy>".into() } else { word.to_owned() }
            };
            WORD.replace_all(text, word).into_owned()
        });
        change(&|text| self.folder.replace_all(text, "").into_owned());
        change(&|text| {
            let home = |found: &Captures<'_>| {
                if found[0].starts_with("/root/doable/projects/") { found[0].to_owned() } else { "<REDACTED:path>".into() }
            };
            HOMES.replace_all(text, home).into_owned()
        });
        change(&|text| {
            let url = |found: &Captures<'_>| {
                if found[2].contains('@') {
                    return "<REDACTED:url>".to_owned();
                }
                let query = if found.get(4).is_some() { "?<REDACTED:query>" } else { "" };
                format!("{}{}{}{query}", &found[1], &found[2], found.get(3).map_or("", |path| path.as_str()))
            };
            URL.replace_all(text, url).into_owned()
        });
        if let Some(people) = &self.people {
            change(&|text| people.replace_all(text, "<REDACTED:user>").into_owned());
        }
        // One that takes too long hides the line.
        for own in &self.own {
            match own {
                Own::Drop(found) if found.is_match(&*text).unwrap_or(true) => return None,
                Own::Drop(_) => {}
                Own::Replace(found, instead) => text = found.try_replacen(&text, 0, instead.as_str()).ok()?.into_owned(),
            }
        }
        Some(text)
    }
}

/// Reads what a program says until it ends. `heard` gets it as it is, and the
/// events of the project get its lines, some at a time.
pub async fn read(
    mut from: impl AsyncRead + Unpin,
    stream: &str,
    (app, project): (Shared, Uuid),
    filter: Arc<Filter>,
    mut heard: impl FnMut(&str),
) {
    let (mut part, mut rest) = (vec![0; 16 * 1024], Vec::new());
    let mut lines: Vec<String> = Vec::new();
    let (mut size, mut first) = (0, 0);
    let events = &app.previews.events;
    loop {
        let flush = lines.len() >= 50 || size >= MAX_LINE;
        let read = tokio::select! {
            biased;
            () = async {}, if flush => None,
            read = from.read(&mut part) => Some(read.unwrap_or(0)),
            () = sleep(Duration::from_millis(50)), if !lines.is_empty() => None,
        };
        let mut ended = false;
        if let Some(count) = read {
            rest.extend_from_slice(&part[..count]);
            ended = count == 0;
            let end = match rest.iter().rposition(|byte| *byte == b'\n') {
                Some(end) => end + 1,
                // A line without an end does not grow for ever.
                None if ended || rest.len() >= 8 * MAX_LINE => rest.len(),
                None => 0,
            };
            let end = if ended { rest.len() } else { end };
            let text: Vec<_> = rest.drain(..end).collect();
            for line in String::from_utf8_lossy(&text).lines() {
                heard(line);
                let Some(line) = filter.apply(line) else { continue };
                let lower = line.to_lowercase();
                let kind = [("error", "build_error"), ("warning", "build_warning")].iter().find(|(word, _)| lower.contains(word));
                size += line.len() + 1;
                let message = kind.map(|(_, kind)| (*kind, line.trim().to_owned()));
                lines.push(line);
                if let Some((kind, message)) = message {
                    let count = lines.len();
                    events.tell(project, "build_log", json!({ "stream": stream, "lines": std::mem::take(&mut lines), "firstLineNo": first }));
                    (size, first) = (0, first + count);
                    events.tell(project, kind, json!({ "message": message }));
                }
            }
        }
        if !lines.is_empty() && (read.is_none() || ended) {
            let count = lines.len();
            events.tell(project, "build_log", json!({ "stream": stream, "lines": std::mem::take(&mut lines), "firstLineNo": first }));
            (size, first) = (0, first + count);
        }
        if ended {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_left_out() {
        let row = |id: &str, pattern: &str| own(&json!({ "filter_id": id, "config": { "pattern": pattern } }));
        let own = [row("deny-pattern", "(?<=pin )\\d+"), row("drop-pattern", "^noise"), row("deny-pattern", "(")];
        let filter = Filter::new("/srv/p/1", ["s3cret", "s3cret-more", "abc"].map(str::to_owned).into_iter(), own.into_iter().flatten().collect());
        for (line, shown) in [
            ("key s3cret-more abc", "key <REDACTED:env> abc"),
            ("at /srv/p/1/src/a.ts:3 and /root/x/y (/home/me/z)", "at src/a.ts:3 and <REDACTED:path> (<REDACTED:path>)"),
            ("GET http://a.b/c?d=e https://u:p@h/", "GET http://a.b/c?<REDACTED:query> <REDACTED:url>"),
            ("a@b.co aB3dE5fG7hI9jK1lM3nO5pQ7rS9tU1vW", "<REDACTED:email> <REDACTED:high-entropy>"),
            ("pin 1234", "pin <REDACTED:custom>"),
            ("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        ] {
            assert_eq!(filter.apply(line).as_deref(), Some(shown));
        }
        assert_eq!(filter.apply("noise"), None);
        assert!(filter.apply(&"é ".repeat(MAX_LINE)).unwrap().ends_with('>'));
    }

    #[test]
    fn events_do_not_pile_up() {
        let events = Events::default();
        let project = Uuid::from_u128(1);
        events.tell(project, "build_error", json!({}));
        for _ in 0..MAX_EVENTS * 2 {
            events.tell(project, "build_log", json!({}));
        }
        let (past, _) = events.follow(project, Some(0));
        assert_eq!(past.len(), MAX_EVENTS);
        assert!(past[0].contains("build_error"));
        assert_eq!(events.follow(project, Some(MAX_EVENTS as u64 * 2)).0.len(), 1);
        for id in 0..MAX_EVENT_PROJECTS as u128 * 2 {
            events.tell(Uuid::from_u128(id), "build_log", json!({}));
        }
        assert_eq!(events.0.lock().len(), MAX_EVENT_PROJECTS);
    }
}
