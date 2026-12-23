//! What Google's servers for this page say. Nobody documents it: these shapes
//! were seen in a browser. Lists take the place of named fields.

use std::collections::HashSet;

use serde_json::Value;
use uuid::Uuid;

use crate::limits::MAX_BROKEN;

/// Why something was not done.
#[derive(Debug, PartialEq)]
pub enum Failure {
    /// Google does not know who this is.
    SignIn,
    /// Several notebooks have the source.
    Which(Vec<Candidate>),
    Other(String),
}

impl From<String> for Failure {
    fn from(why: String) -> Self {
        Self::Other(why)
    }
}

impl From<&str> for Failure {
    fn from(why: &str) -> Self {
        Self::Other(why.into())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub notebook: String,
    pub source: String,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub id: String,
    pub title: String,
    pub url: Option<String>,
}

impl Source {
    pub fn kind(&self) -> &'static str {
        match self.url.as_deref() {
            Some(url) if url.contains("youtube.com") || url.contains("youtu.be") => "youtube",
            Some(url) if url.starts_with("http") => "web",
            Some(_) => "unknown",
            None => "file_or_pasted",
        }
    }
}

#[derive(Debug, PartialEq)]
pub struct Notebook {
    pub id: String,
    pub title: String,
    pub emoji: Option<String>,
    pub sources: Vec<Source>,
}

/// An infographic. It is listed at once, and has its picture minutes later.
#[derive(Clone, Debug, PartialEq)]
pub struct Drawing {
    pub id: String,
    pub picture: Option<String>,
}

const REJECTED: &str = "This can mean a daily generation limit or quota was hit — check the NotebookLM Studio panel.";
const NOT_SIGNED_IN: u64 = 16;

/// The answer to one question, or `None` when it is empty.
pub fn answer(text: &str, question: &str) -> Result<Option<Value>, Failure> {
    let lines = text.lines().map(str::trim).filter(|line| line.starts_with("[["));
    let parsed = lines.filter_map(|line| serde_json::from_str::<Vec<Value>>(line).ok()).flatten();
    let row = parsed.into_iter().find(|row| row[0] == "wrb.fr" && row[1] == question);
    let row = row.ok_or("NotebookLM gave an answer that is not understood. Please try again.")?;
    let code = row[5][0].as_u64();
    if code == Some(NOT_SIGNED_IN) {
        return Err(Failure::SignIn);
    }
    match (row[2].as_str(), code) {
        (Some(inner), _) => Ok(Some(serde_json::from_str(inner).map_err(|error| error.to_string())?)),
        (None, Some(code)) => Err(format!("NotebookLM rejected the request (gRPC code {code}). {REJECTED}").into()),
        (None, None) => Ok(None),
    }
}

fn source(given: &Value) -> Option<Source> {
    let id = given[0][0].as_str().or(given[0].as_str())?;
    let title = given[1].as_str().unwrap_or_default();
    Some(Source { id: id.into(), title: title.into(), url: given[2][5][0].as_str().map(str::to_owned) })
}

/// The sources of an opened notebook. `None` when there is no such list, which
/// is not the same as an empty one.
pub fn sources(opened: &Value) -> Option<Vec<Source>> {
    Some(opened[0][1].as_array()?.iter().filter_map(source).collect())
}

pub fn notebooks(listed: &Value) -> Vec<Notebook> {
    let all = listed[0].as_array().into_iter().flatten();
    all.filter_map(|one| {
        Some(Notebook {
            id: one[2].as_str()?.into(),
            title: one[0].as_str().unwrap_or_default().into(),
            emoji: one[3].as_str().map(str::to_owned),
            sources: one[1].as_array().into_iter().flatten().filter_map(source).collect(),
        })
    })
    .collect()
}

/// The first text that is right, anywhere inside.
fn find<'a>(value: &'a Value, is_right: &impl Fn(&str) -> bool) -> Option<&'a str> {
    match value {
        Value::String(text) => is_right(text).then_some(text),
        Value::Array(list) => list.iter().find_map(|one| find(one, is_right)),
        Value::Object(map) => map.values().find_map(|one| find(one, is_right)),
        _ => None,
    }
}

pub fn is_id(text: &str) -> bool {
    text.len() == 36 && Uuid::try_parse(text).is_ok()
}

/// The id of a source that was added.
pub fn added(value: &Value) -> Option<String> {
    find(value, &is_id).map(str::to_owned)
}

/// All infographics of a notebook. `is_picture` knows the addresses of pictures.
pub fn drawings(value: &Value, is_picture: &impl Fn(&str) -> bool) -> Vec<Drawing> {
    const INFOGRAPHIC: u64 = 7;
    fn walk(value: &Value, is_picture: &impl Fn(&str) -> bool, found: &mut Vec<Drawing>) {
        let Some(list) = value.as_array() else { return };
        let id = value[0].as_str().filter(|id| id.len() > 20);
        if let Some(id) = id
            && value[2] == INFOGRAPHIC
            && value[3].is_array()
        {
            found.push(Drawing { id: id.into(), picture: find(value, is_picture).map(str::to_owned) });
            return;
        }
        list.iter().for_each(|one| walk(one, is_picture, found));
    }
    let mut found = Vec::new();
    walk(value, is_picture, &mut found);
    found
}

/// Whether there are others than those that had their picture before, and the
/// picture of such a one.
pub fn fresh(drawings: &[Drawing], before: &HashSet<String>) -> (bool, Option<String>) {
    let mut new = drawings.iter().filter(|one| !before.contains(&one.id)).peekable();
    (new.peek().is_some(), new.find_map(|one| one.picture.clone()))
}

/// Where the list that begins the text ends.
fn end_of_list(text: &[u8]) -> Option<usize> {
    let (mut depth, mut quoted, mut escaped) = (0_usize, false, false);
    for (at, byte) in text.iter().enumerate() {
        match byte {
            _ if escaped => escaped = false,
            b'\\' => escaped = true,
            b'"' => quoted = !quoted,
            b'[' if !quoted => depth += 1,
            b']' if !quoted => {
                depth -= 1;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => {}
        }
    }
    None
}

/// The text the AI wrote. It comes in parts, of which each has all that was
/// written until then, so the last one counts.
pub fn written(text: &str) -> Option<String> {
    let text = text.strip_prefix(")]}'").unwrap_or(text);
    let (mut rest, mut broken, mut last) = (text, 0, None);
    while let Some(start) = rest.find('[') {
        rest = &rest[start..];
        let Some(end) = end_of_list(rest.as_bytes()) else {
            broken += 1;
            if broken > MAX_BROKEN {
                break;
            }
            rest = &rest[1..];
            continue;
        };
        if let Ok(part) = serde_json::from_str(&rest[..=end]) {
            let mut lines = Vec::new();
            parts(&part, &mut lines);
            last = Some(lines.join("\n")).filter(|text| !text.is_empty()).or(last);
        }
        rest = &rest[end + 1..];
    }
    last
}

fn parts(value: &Value, lines: &mut Vec<String>) {
    let Some(list) = value.as_array() else { return };
    let inner = value[2].as_str().filter(|_| value[0] == "wrb.fr");
    let Some(inner) = inner else { return list.iter().for_each(|one| parts(one, lines)) };
    if let Ok(inner) = serde_json::from_str::<Vec<Value>>(inner)
        && inner.len() > 2
    {
        texts(&inner[0], lines);
    }
}

fn texts(value: &Value, lines: &mut Vec<String>) {
    match value {
        // Where in the source something is: from, until, and what is there.
        Value::Array(list) if list.len() >= 2 && list[0].is_number() && list[1].is_number() => {}
        Value::Array(list) if list.len() >= 3 && list[0].is_null() && list[1].is_number() && list[2].is_number() => {}
        Value::Array(list) => list.iter().for_each(|one| texts(one, lines)),
        Value::String(text) if !text.trim().is_empty() && !is_id(text.trim()) => lines.push(text.trim().to_owned()),
        _ => {}
    }
}

/// What the page has to say in its requests.
#[derive(Debug, PartialEq)]
pub struct Tokens {
    pub at: String,
    pub version: String,
    pub session: String,
}

impl Tokens {
    pub fn read(page: &str) -> Option<Self> {
        let after = |start: &str| Some(page.split_once(start)?.1.split_once('"')?.0).filter(|text| !text.is_empty());
        Some(Self {
            at: after(r#""SNlM0e":""#)?.into(),
            version: format!("boq_labs-tailwind-{}", after(r#""boq_labs-tailwind-"#)?),
            session: after(r#""FdrFJe":""#).unwrap_or_default().into(),
        })
    }
}

/// The id in the address of a notebook.
pub fn notebook_of(url: &str) -> Option<&str> {
    let id = url.split_once("notebook/")?.1.get(..36)?;
    is_id(id).then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ID: &str = "11111111-1111-4111-8111-111111111111";

    #[test]
    fn answers_are_found_among_others() {
        let text = |row: Value| format!(")]}}'\n\n25\n[[\"di\",1]]\n99\n{}\n", json!([["af.httprm", 1], row]));
        let row = |inner: Value, error: Value| json!(["wrb.fr", "abc", inner, null, null, error, "generic"]);
        assert_eq!(answer(&text(row(json!("[1]"), json!(null))), "abc"), Ok(Some(json!([1]))));
        assert_eq!(answer(&text(row(json!(null), json!(null))), "abc"), Ok(None));
        assert_eq!(answer(&text(row(json!(null), json!([16]))), "abc"), Err(Failure::SignIn));
        let Err(Failure::Other(why)) = answer(&text(row(json!(null), json!([8]))), "abc") else { panic!() };
        assert!(why.contains("rejected the request (gRPC code 8)"));
        assert!(answer(&text(row(json!("[1]"), json!(null))), "other").is_err());
        assert!(answer("<html>", "abc").is_err());
    }

    #[test]
    fn notebooks_and_sources() {
        let youtube = json!([["s1"], "Video", [0, 1, 2, 3, 4, ["https://www.youtube.com/watch?v=1", "1", "Channel"]]]);
        let listed = json!([[["Mine", [youtube, [["s2"], "Notes", null], 5], ID, "📓"], ["broken"], 3]]);
        let all = notebooks(&listed);
        assert_eq!((all.len(), &*all[0].id, &*all[0].title, all[0].emoji.as_deref()), (1, ID, "Mine", Some("📓")));
        assert_eq!(all[0].sources.iter().map(Source::kind).collect::<Vec<_>>(), ["youtube", "file_or_pasted"]);
        assert_eq!(sources(&json!([["Mine", [youtube]]])).unwrap()[0].id, "s1");
        assert_eq!(sources(&json!([["Mine", []]])), Some(vec![]));
        assert_eq!(sources(&json!(null)), None);
        assert!(notebooks(&json!(null)).is_empty());
        assert_eq!(added(&json!([[["x", [ID]]]])).as_deref(), Some(ID));
        assert_eq!(notebook_of(&format!("https://notebooklm.google.com/notebook/{ID}?a")), Some(ID));
        assert_eq!(notebook_of("https://notebooklm.google.com/notebook/é"), None);
    }

    #[test]
    fn a_picture_is_the_one_of_an_infographic() {
        let is_picture = |text: &str| text.starts_with("https://pictures/");
        let other = "22222222-2222-4222-8222-222222222222";
        let list = json!([[
            ["33333333-3333-4333-8333-333333333333", "Sound", 1, [[["s"]]], "https://pictures/cover"],
            [ID, "Old", 7, [[["s"]]], [null, ["https://pictures/old"]]],
            [other, null, 7, [[["s"]]], null],
        ]]);
        let found = drawings(&list, &is_picture);
        assert_eq!(found, [
            Drawing { id: ID.into(), picture: Some("https://pictures/old".into()) },
            Drawing { id: other.into(), picture: None },
        ]);
        assert_eq!(fresh(&found, &HashSet::from([ID.into()])), (true, None));
        assert_eq!(fresh(&found, &HashSet::new()), (true, Some("https://pictures/old".into())));
        assert_eq!(fresh(&found, &HashSet::from([ID.into(), other.into()])), (false, None));
    }

    #[test]
    fn the_last_text_counts() {
        let part = |text: &str| {
            let inner = json!([[text, null, [ID], [[0, 12, ["said in the video"]], [null, 3, 4, "x"]]], null, 1]);
            json!([["wrb.fr", null, inner.to_string()]]).to_string()
        };
        let text = format!(")]}}'\n\n120\n{}\n130\n{}\n40\n[[\"di\",9]]\n", part("Thinking ]\""), part(" The answer [1] \n"));
        assert_eq!(written(&text).as_deref(), Some("The answer [1]"));
        assert_eq!(written(&format!("[ {}", part("Cut")).replace(")]}'", "")).as_deref(), Some("Cut"));
        assert_eq!(written("nothing"), None);
        assert_eq!(written(&"[".repeat(1 << 20)), None);
    }

    #[test]
    fn tokens_are_in_the_page() {
        let page = r#"<script>{"SNlM0e":"AB:1","FdrFJe":"-5","cfb2h":"boq_labs-tailwind-frontend_2026"}</script>"#;
        let tokens = Tokens { at: "AB:1".into(), version: "boq_labs-tailwind-frontend_2026".into(), session: "-5".into() };
        assert_eq!(Tokens::read(page), Some(tokens));
        assert_eq!(Tokens::read("<html>Sign in</html>"), None);
    }
}
