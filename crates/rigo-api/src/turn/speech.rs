//! What the AI says in a turn, sorted into what it thinks and what is for the user.
//! Many models think aloud before they use a tool, so a text is a thought until
//! that is clear.

use super::tags::{Kind, Tags};

/// A text that is longer than this is no thought.
const MAX_GUESS: usize = 8000;

#[derive(Default)]
pub struct Speech {
    pub said: String,
    pub thought: String,
    /// Shown as a thought, but perhaps it is the answer.
    guess: String,
    /// Whether what comes now is a guess no more.
    sure: bool,
    /// Whether everything is for the user, as when the AI is told to go on.
    pub plain: bool,
    tags: Tags,
    message: String,
    /// How much of this message was read, in bytes.
    read: usize,
    /// Whether it wrote down calls of tools instead of making them.
    pub wrote_calls: bool,
}

/// What to show: a kind of event and its text.
pub type Pieces = Vec<(&'static str, String)>;

impl Speech {
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn len(&self) -> usize {
        self.said.len() + self.thought.len() + self.guess.len()
    }

    /// All thoughts until now.
    pub fn thoughts(&self) -> String {
        format!("{}{}", self.thought, self.guess)
    }

    /// A part of a message.
    pub fn hear(&mut self, message: &str, part: &str) -> Pieces {
        let mut pieces = Pieces::new();
        if !message.is_empty() && message != self.message {
            let first = self.message.is_empty();
            pieces.extend(self.flush());
            message.clone_into(&mut self.message);
            self.read = 0;
            if !first && !self.said.is_empty() {
                self.said.push_str("\n\n");
                pieces.push(("text_delta", "\n\n".into()));
            }
        }
        self.read += part.len();
        for (kind, text) in self.tags.push(part) {
            self.sort(kind, text, &mut pieces);
        }
        pieces
    }

    /// The whole message. Not all services send parts.
    pub fn complete(&mut self, message: &str, text: &str) -> Pieces {
        let read = if message == self.message { self.read } else { 0 };
        let mut pieces = match text.get(read..) {
            Some(rest) if !rest.is_empty() => self.hear(message, rest),
            _ => Pieces::new(),
        };
        pieces.extend(self.flush());
        pieces
    }

    pub fn think(&mut self, text: &str) -> Pieces {
        self.thought.push_str(text);
        vec![("thinking", text.into())]
    }

    fn sort(&mut self, kind: Kind, text: String, pieces: &mut Pieces) {
        match kind {
            Kind::Tool => {
                self.wrote_calls = true;
                pieces.push(("tool_delta", text));
            }
            Kind::Thought => pieces.extend(self.think(&text)),
            Kind::Text if self.sure || self.plain => {
                self.said.push_str(&text);
                pieces.push(("text_delta", text));
            }
            Kind::Text => {
                self.guess.push_str(&text);
                pieces.push(("thinking", text));
                if self.guess.len() > MAX_GUESS {
                    self.sure = true;
                    let text = std::mem::take(&mut self.guess);
                    self.said.push_str(&text);
                    pieces.push(("thinking_to_text", text));
                }
            }
        }
    }

    /// What was held back because it could have been a tag.
    fn flush(&mut self) -> Pieces {
        let mut pieces = Pieces::new();
        if let Some((kind, text)) = self.tags.finish() {
            self.sort(kind, text, &mut pieces);
        }
        self.tags = Tags::default();
        pieces
    }

    /// The AI uses a tool, so what came before was a thought.
    pub fn use_tool(&mut self) -> Pieces {
        let pieces = self.flush();
        self.thought.push_str(&std::mem::take(&mut self.guess));
        self.sure = true;
        pieces
    }

    /// What comes after a tool may be a thought again.
    pub fn end_tool(&mut self) {
        self.sure = false;
    }

    /// The AI has stopped. Without tools, and when there is nothing else, what it
    /// thought aloud was its answer.
    pub fn end(&mut self, used_tools: bool) -> Pieces {
        let mut pieces = self.flush();
        let guess = std::mem::take(&mut self.guess);
        if !used_tools && self.said.is_empty() && !guess.trim().is_empty() {
            self.said = guess.trim().to_owned();
            pieces.push(("thinking_to_text", self.said.clone()));
        } else {
            self.thought.push_str(&guess);
        }
        self.sure = false;
        self.message.clear();
        pieces
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(pieces: Pieces) -> Vec<String> {
        pieces.into_iter().map(|(kind, text)| format!("{kind}:{text}")).collect()
    }

    #[test]
    fn an_answer_without_tools_is_for_the_user() {
        let mut speech = Speech::default();
        assert_eq!(kinds(speech.hear("1", "Hello ")), ["thinking:Hello "]);
        assert_eq!(kinds(speech.complete("1", "Hello you")), ["thinking:you"]);
        assert_eq!(kinds(speech.end(false)), ["thinking_to_text:Hello you"]);
        assert_eq!((&*speech.said, &*speech.thought), ("Hello you", ""));
    }

    #[test]
    fn what_comes_before_a_tool_is_a_thought() {
        let mut speech = Speech::default();
        speech.hear("1", "Let me look");
        speech.use_tool();
        speech.end_tool();
        assert_eq!(kinds(speech.complete("2", "Done")), ["thinking:Done"]);
        assert_eq!(kinds(speech.end(true)), [""; 0]);
        assert_eq!((&*speech.said, &*speech.thought), ("", "Let me lookDone"));
        speech.plain = true;
        assert_eq!(kinds(speech.hear("3", "Now")), ["text_delta:Now"]);
        assert_eq!(kinds(speech.hear("4", "Next")), ["text_delta:\n\n", "text_delta:Next"]);
    }

    #[test]
    fn a_long_text_is_no_thought() {
        let mut speech = Speech::default();
        let long = "a".repeat(MAX_GUESS + 1);
        assert_eq!(speech.hear("1", &long)[1].0, "thinking_to_text");
        assert_eq!(kinds(speech.hear("1", "b")), ["text_delta:b"]);
        assert_eq!(speech.said.len(), MAX_GUESS + 2);
        assert!(speech.thoughts().is_empty());
    }
}
