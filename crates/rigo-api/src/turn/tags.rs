//! Takes apart what a model writes: some put what they think, or calls of tools
//! that they only write down, between tags in their answer.

use std::{mem::take, sync::LazyLock};

use regex::Regex;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Kind {
    #[default]
    Text,
    Thought,
    Tool,
}

macro_rules! patterns {
    ($($name:ident = $pattern:expr;)*) => {
        $(static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).expect("a valid pattern"));)*
    };
}

patterns! {
    THOUGHT = r"(?i)<think>|<rationale>|<\|?channel\|?>thought";
    THOUGHT_END = r"(?i)</think>|</rationale>|<\|?channel\|?>";
    TOOL = r"(?i)<function\b[^>]*>";
    TOOL_END = r"(?i)</function>";
    ANSWER = r"(?i)</?answer>";
    // What could become a tag.
    START = r"(?i)<(?:/?[a-z|]*|function\s[^>]*|\|?channel\|?>t?h?o?u?g?h?)$";
}

/// A tag that is longer than this is none.
const MAX_TAG: usize = 256;

/// Reads an answer in parts.
#[derive(Default)]
pub struct Tags {
    inside: Kind,
    held: String,
    /// Whether there was any text. Some models only write the end of a thought.
    spoke: bool,
    /// Whether a tag was just read. The line may end after it.
    fresh: bool,
}

type Parts = Vec<(Kind, String)>;

impl Tags {
    pub fn push(&mut self, part: &str) -> Parts {
        let mut parts = Parts::new();
        let given = take(&mut self.held) + part;
        let mut rest = ANSWER.replace_all(&given, "").into_owned();
        while !rest.is_empty() {
            if take(&mut self.fresh) && rest.starts_with('\n') {
                rest.remove(0);
                continue;
            }
            let kind = self.inside;
            let found = match kind {
                Kind::Thought => THOUGHT_END.find(&rest).map(|end| (end, Kind::Text)),
                Kind::Tool => TOOL_END.find(&rest).map(|end| (end, Kind::Text)),
                Kind::Text => {
                    let thought = THOUGHT.find(&rest).map(|start| (start, Kind::Thought));
                    let tool = TOOL.find(&rest).map(|start| (start, Kind::Tool));
                    thought.into_iter().chain(tool).min_by_key(|(found, _)| found.start())
                }
            };
            if let Some((tag, next)) = found {
                let (start, end) = (tag.start(), tag.end());
                self.add(&mut parts, kind, &rest[..start]);
                if next == Kind::Tool {
                    // It says which tool.
                    parts.push((next, rest[start..end].to_owned()));
                }
                rest.drain(..end);
                self.fresh = true;
                self.inside = next;
                continue;
            }
            if kind == Kind::Text
                && let Some(end) = THOUGHT_END.find(&rest)
                && START.find(&rest).is_none_or(|start| start.start() != end.start())
            {
                let (start, end) = (end.start(), end.end());
                let kind = if self.spoke { Kind::Text } else { Kind::Thought };
                self.add(&mut parts, kind, &rest[..start]);
                rest.drain(..end);
                self.fresh = true;
                continue;
            }
            let start = START.find(&rest).map(|start| start.start()).filter(|start| rest.len() - start < MAX_TAG);
            let start = start.unwrap_or(rest.len());
            self.held = rest.split_off(start);
            self.add(&mut parts, kind, &rest);
            break;
        }
        parts
    }

    fn add(&mut self, parts: &mut Parts, kind: Kind, text: &str) {
        if !text.is_empty() {
            self.spoke |= kind == Kind::Text;
            parts.push((kind, text.to_owned()));
        }
    }

    /// What was held back, at the end.
    pub fn finish(&mut self) -> Option<(Kind, String)> {
        Some((self.inside, take(&mut self.held))).filter(|(_, text)| !text.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::{Kind::*, *};

    /// The same for all sizes of parts.
    fn read(text: &str) -> Parts {
        let letters: Vec<char> = text.chars().collect();
        let read = |size: usize| {
            let mut tags = Tags::default();
            let mut parts = Parts::new();
            let mut all: Parts =
                letters.chunks(size).flat_map(|part| tags.push(&part.iter().collect::<String>())).collect();
            all.extend(tags.finish());
            for (kind, text) in all {
                match parts.last_mut() {
                    Some((last, before)) if *last == kind => before.push_str(&text),
                    _ => parts.push((kind, text)),
                }
            }
            parts
        };
        let whole = read(letters.len().max(1));
        for size in 1..12 {
            assert_eq!(read(size), whole, "in parts of {size}");
        }
        whole
    }

    #[test]
    fn thoughts_and_calls_are_told_apart() {
        let text = |kind: Kind, text: &str| (kind, text.to_owned());
        assert_eq!(read("Hello < there"), [text(Text, "Hello < there")]);
        assert_eq!(read("<think>\nwhy</think>\nyes"), [text(Thought, "why"), text(Text, "yes")]);
        assert_eq!(Tags::default().push("why</think>yes"), [text(Thought, "why"), text(Text, "yes")]);
        let mut tags = Tags::default();
        assert_eq!(tags.push("why"), [text(Text, "why")]);
        assert_eq!(tags.push("</think>yes"), [text(Text, "yes")]);
        assert_eq!(read("<|channel>thought\na<channel|>b"), [text(Thought, "a"), text(Text, "b")]);
        assert_eq!(read("a <rationale>b</rationale> c"), [text(Text, "a "), text(Thought, "b"), text(Text, " c")]);
        assert_eq!(read("<answer>42</answer>"), [text(Text, "42")]);
        assert_eq!(
            read("ok <function name=\"x\">{}</function>done"),
            [text(Text, "ok "), text(Tool, "<function name=\"x\">{}"), text(Text, "done")],
        );
        assert_eq!(read("<think>no end"), [text(Thought, "no end")]);
        assert_eq!(read("ends with <thi"), [text(Text, "ends with <thi")]);
    }

    #[test]
    fn little_is_held() {
        let mut tags = Tags::default();
        for _ in 0..1000 {
            tags.push("<think>more and more ");
            assert!(tags.held.len() < 16);
        }
        tags.push("</think>");
        let mut tags = Tags::default();
        for _ in 0..10_000 {
            tags.push("<aaaa");
        }
        assert!(tags.held.len() < 16);
        for _ in 0..10_000 {
            tags.push("|||||||||||");
        }
        assert!(tags.held.len() < MAX_TAG);
    }
}
