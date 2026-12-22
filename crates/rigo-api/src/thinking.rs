//! Takes what a model thinks out of what it says. Some write it into their
//! answer, as `<think>...</think>` or `[plan]...[/plan]`.

use std::mem::take;

const NAMES: [&str; 17] = [
    "think", "thinking", "analysis", "reasoning", "scratchpad", "reflection", "plan", "cot", "thought", "deliberation",
    "rationale", "inner_monologue", "chain_of_thought", "meta_reasoning", "self_reflection", "solve", "planner",
];
/// A tag that is longer than this is none.
const MAX_TAG: usize = 256;
const FENCE: &str = "```";

#[derive(Default)]
enum Inside {
    #[default]
    Answer,
    /// Shown as it is, with all tags in it.
    Code,
    Thought { end: String },
}

/// Reads an answer in parts.
#[derive(Default)]
pub struct Thinking {
    inside: Inside,
    /// Not decided yet: the start of a tag, or of the end of a thought. A thought
    /// in square brackets stays here until its end, since it may be a link.
    held: String,
    /// How much of a thought was searched for its end.
    searched: usize,
}

enum Tag {
    No,
    /// It could become one.
    Maybe,
    Yes { length: usize, end: String },
}

/// What starts with `<` or `[`.
fn tag(text: &str) -> Tag {
    let (open, close) = if text.starts_with('<') { ('<', '>') } else { ('[', ']') };
    let rest = &text[1..];
    let name = rest.find(|c: char| !c.is_ascii_alphanumeric() && c != '_');
    let Some(length) = name else {
        let given = rest.to_ascii_lowercase();
        return if NAMES.iter().any(|name| name.starts_with(&given)) { Tag::Maybe } else { Tag::No };
    };
    let name = rest[..length].to_ascii_lowercase();
    if !NAMES.contains(&&*name) {
        return Tag::No;
    }
    match text.find(close) {
        Some(at) if at < MAX_TAG => Tag::Yes { length: at + 1, end: format!("{open}/{name}{close}") },
        None if text.len() < MAX_TAG => Tag::Maybe,
        _ => Tag::No,
    }
}

fn find(text: &str, end: &str) -> Option<usize> {
    text.as_bytes().windows(end.len()).position(|part| part.eq_ignore_ascii_case(end.as_bytes()))
}

/// The start of the last `count` bytes, or a little before it.
fn tail(text: &str, count: usize) -> usize {
    text.floor_char_boundary(text.len().saturating_sub(count))
}

impl Thinking {
    /// What can be shown now.
    pub fn push(&mut self, part: &str) -> String {
        self.held.push_str(part);
        let mut shown = String::new();
        loop {
            match &self.inside {
                Inside::Thought { end } => {
                    let Some(at) = find(&self.held[self.searched..], end) else {
                        self.searched = tail(&self.held, end.len() - 1);
                        if end.starts_with('<') {
                            self.held.drain(..take(&mut self.searched));
                        }
                        return shown;
                    };
                    self.held.drain(..self.searched + at + end.len());
                    self.searched = 0;
                    self.inside = Inside::Answer;
                }
                Inside::Code => {
                    let Some(at) = self.held.find(FENCE) else {
                        let ticks = self.held.len() - self.held.trim_end_matches('`').len();
                        shown.extend(self.held.drain(..self.held.len() - ticks));
                        return shown;
                    };
                    shown.extend(self.held.drain(..at + FENCE.len()));
                    self.inside = Inside::Answer;
                }
                Inside::Answer => {
                    let at = self.held.find(['`', '<', '[']).unwrap_or(self.held.len());
                    shown.extend(self.held.drain(..at));
                    if self.held.is_empty() {
                        return shown;
                    }
                    if self.held.starts_with(FENCE) {
                        shown.extend(self.held.drain(..FENCE.len()));
                        self.inside = Inside::Code;
                    } else if FENCE.starts_with(&self.held) {
                        return shown;
                    } else {
                        match if self.held.starts_with('`') { Tag::No } else { tag(&self.held) } {
                            Tag::Maybe => return shown,
                            Tag::No => shown.extend(self.held.drain(..1)),
                            Tag::Yes { length, end } => {
                                if end.starts_with('<') {
                                    self.held.drain(..length);
                                } else {
                                    self.searched = length;
                                }
                                self.inside = Inside::Thought { end };
                            }
                        }
                    }
                }
            }
        }
    }

    /// What is left at the end. A model that stopped in its thoughts has not said
    /// anything after them.
    pub fn finish(self) -> String {
        match self.inside {
            Inside::Thought { end } if end.starts_with('<') => String::new(),
            _ => self.held,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same for all sizes of parts.
    fn shown(text: &str) -> String {
        let read = |size: usize| {
            let mut thinking = Thinking::default();
            let letters: Vec<char> = text.chars().collect();
            let mut shown: String =
                letters.chunks(size).map(|part| thinking.push(&part.iter().collect::<String>())).collect();
            shown.push_str(&thinking.finish());
            shown
        };
        let whole = read(text.len().max(1));
        for size in 1..8 {
            assert_eq!(read(size), whole, "in parts of {size}");
        }
        whole
    }

    #[test]
    fn thoughts_are_left_out() {
        for name in NAMES {
            assert_eq!(shown(&format!("Hi <{name}>secret é</{name}> there")), "Hi  there");
            assert_eq!(shown(&format!("Hi [{name}]secret[/{name}] there")), "Hi  there");
        }
        assert_eq!(shown("Hi <Think class=\"x\">a</THINK>bye"), "Hi bye");
        assert_eq!(shown("<think>one</think>1<plan>two</plan>2[cot]three[/cot]3"), "123");
        assert_eq!(shown("Hello <thinking>a<plan>b</plan>c</thinking> world"), "Hello  world");
        assert_eq!(shown("a<think>never done </thin"), "a");
        assert_eq!(shown("<think>it writes ``` once</think>ok"), "ok");
    }

    #[test]
    fn everything_else_stays() {
        for text in [
            "", "Just an answer.", "a < b, b > a [1] `x` ``y``", "<planet> <b>x</b> [planet]", "ends in <thi", "ends in `",
            "```think\nprint('hi')\n```\nAfter", "```\n<think>code</think>\n``` é", "```\n<think>not closed",
            "see [plan](https://a.example) for more",
        ] {
            assert_eq!(shown(text), text);
        }
        let long = format!("<think {}>a</think>", "x".repeat(MAX_TAG));
        assert_eq!(shown(&long), long);
    }

    #[test]
    fn thoughts_are_not_kept() {
        let mut thinking = Thinking::default();
        thinking.push("<think>");
        for _ in 0..1000 {
            assert_eq!(thinking.push("and so on, "), "");
            assert!(thinking.held.len() < 16);
        }
    }
}
