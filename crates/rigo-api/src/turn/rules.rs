//! When the AI stops too early: whether it is told to go on, and how.

use regex::Regex;
use serde_json::Value;

use super::words::text_of;

pub const MOST: usize = 6;

pub const NO_FILES: &str = "The AI needed more steps than expected. It may be blocked by a configuration issue. Check the \
preview for errors or try a simpler request.";

fn has(text: &str, words: &str) -> bool {
    Regex::new(words).expect("a constant").is_match(text)
}

/// A message about an element that was picked in the preview.
pub fn is_visual(message: &str) -> bool {
    message.trim_start().get(..13).is_some_and(|start| start.eq_ignore_ascii_case("[Visual Edit]"))
}

/// Whether the user wants something to be changed, and not only to know something.
pub fn wants_build(message: &str) -> bool {
    const BUILD: &str = r"\b(build|create|make|add|implement|fix|update|modify|change|edit|write|generate|scaffold|refactor|deploy|publish|install|setup|set up|configure|design|develop|extend|enhance|improve|delete|remove|rename|move)\b";
    const READ: &str = r"\b(read|show|tell me|what is|what does|what's|explain|describe|summari[sz]e|list|find|search|check|inspect|look at|view|open|display|print|how does|why does|count)\b";
    let message = message.trim().to_lowercase();
    if message.is_empty() || is_visual(&message) || has(&message, BUILD) {
        return true;
    }
    !has(&message, READ) && message.split_whitespace().count() >= 25
}

/// Whether a tool made what the user wants: a file, or a document.
fn made_something(tool: &str) -> bool {
    const WRITE: [&str; 7] = ["create_file", "edit_file", "write_file", "create", "edit", "write", "apply_patch"];
    const BUILD: [&str; 7] = [
        "build_deck", "render_deck", "render_web_slides", "build_presentation", "build_markdown", "build_spreadsheet",
        "build_pdf",
    ];
    let ends = |name: &&str| {
        tool.strip_suffix(*name).is_some_and(|start| start.is_empty() || start.ends_with(['_', '.']))
    };
    WRITE.contains(&tool) || BUILD.iter().any(|name| ends(name))
}

pub fn made_any(calls: &[(String, Value)]) -> bool {
    calls.iter().any(|(tool, _)| made_something(tool))
}

/// What to do after the AI has stopped.
#[derive(Debug, PartialEq)]
pub enum Next {
    Enough,
    /// Tell it this.
    GoOn(&'static str),
    /// Tell the user this.
    GiveUp(&'static str),
}

/// Remembers how often the AI only looked at things.
pub struct Rounds {
    visual: bool,
    pub count: usize,
    read: Vec<String>,
}

impl Rounds {
    pub fn new(message: &str) -> Self {
        Self { visual: is_visual(message), count: 0, read: Vec::new() }
    }

    pub fn next(&mut self, calls: &[(String, Value)]) -> Next {
        if calls.is_empty() || made_any(calls) {
            return Next::Enough;
        }
        if self.count >= MOST {
            return Next::GiveUp(NO_FILES);
        }
        const READ: [&str; 7] = ["read_file", "list_files", "search_files", "read", "list", "search", "view"];
        let last = if self.count == 0 { calls } else { &calls[calls.len().saturating_sub(20)..] };
        let mut read: Vec<_> = last.iter().filter(|(tool, _)| READ.contains(&&**tool)).map(|(_, arguments)| {
            text_of(arguments, &["path", "file_path", "filePath", "name"]).unwrap_or_default().to_owned()
        }).collect();
        read.sort();
        if self.count > 0 && read == self.read && read.iter().any(|name| !name.is_empty()) {
            return Next::GiveUp(
                "The AI appears to be stuck reading the same files without making progress. Try rephrasing your request or \
                 check the preview for errors.",
            );
        }
        self.read = read;
        self.count += 1;
        if self.count >= if self.visual { 5 } else { 3 } {
            return Next::GiveUp(if self.visual {
                "I couldn't apply the visual edit automatically. Try rephrasing — for example, name the exact change ('add a \
                 fade-in animation', 'change the color to red')."
            } else {
                "The AI has been investigating without making changes. Please provide more specific guidance, or check the \
                 preview console for errors."
            });
        }
        Next::GoOn(if self.visual {
            "You have the selector and the user's intent. Make the edit NOW with edit_file — modify the JSX/HTML for that \
             exact element only. Do not read any more files. Apply the change in a single edit_file call. Reply with one \
             short sentence describing what you changed."
        } else {
            "You explored the project and installed packages but haven't created any files yet. Continue building NOW — \
             create all the files the user asked for. Do NOT stop until the app is working in the preview."
        })
    }
}

/// What to say when a preview has an error that its browser found.
pub fn repair(error: &str, context: &str) -> String {
    let context = if context.is_empty() { String::new() } else { format!("\nContext:\n{context}\n") };
    format!(
        "URGENT: The live preview has a runtime error that the user can see in their browser. You MUST fix this now.\n\n\
         Error details:\n{error}\n{context}\n\
         RULES for fixing:\n\
         1. Read the file that has the error FIRST\n\
         2. If it's \"Failed to resolve import 'X'\" → install the package with install_package, then re-save the importing \
         file\n\
         3. If it's a syntax error → read the file, find the exact issue, rewrite the COMPLETE file\n\
         4. If it's \"X is not exported\" → read the exporting file and fix the export\n\
         5. If it's a runtime error → read src/App.tsx and any mentioned files, fix the logic\n\
         6. After fixing, verify by reading the file again\n\n\
         Fix it now. Do NOT explain — just fix."
    )
}

/// What to show for an error of the runtime, and whether it is of no use to go on.
pub fn error(data: &Value) -> (String, bool) {
    let said = ["message", "errorType"].iter().find_map(|name| data[*name].as_str()).unwrap_or("Unknown error");
    let status = data["statusCode"].as_u64();
    let lower = said.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| lower.contains(word));
    if status == Some(404) || has(&["404"]) {
        return ("The AI model is unavailable (404). Check your model ID and provider settings.".into(), false);
    }
    if status == Some(401) || has(&["unauthorized", "not authorized"]) {
        return ("Authentication failed with the AI provider. Check your API key.".into(), false);
    }
    if matches!(status, Some(429 | 503)) || has(&["rate limit", "rate_limit", "quota"]) {
        let start: String = said.chars().take(200).collect();
        let text = format!(
            "⚠️ Rate limit exceeded — the AI provider is rejecting requests due to too many calls. Please wait a minute \
             before trying again, or switch to a different model in AI Settings. (Provider error: {start})"
        );
        return (text, true);
    }
    (super::words::clean(said), false)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn questions_do_not_become_buildings() {
        for (message, build) in [
            ("read the App file", false), ("What does this do?", false), ("make it blue", true), ("", true),
            ("  [visual edit] this one", true), ("hello there", false), ("show me how to add a cart", true),
        ] {
            assert_eq!(wants_build(message), build, "{message}");
        }
        assert!(wants_build(&"a shop for cats ".repeat(7)));
    }

    #[test]
    fn the_ai_goes_on_only_when_that_helps() {
        let read = |name: &str| ("read_file".to_owned(), json!({ "path": name }));
        let mut rounds = Rounds::new("build a shop");
        assert_eq!(rounds.next(&[]), Next::Enough);
        assert!(matches!(rounds.next(&[read("a")]), Next::GoOn(text) if text.starts_with("You explored")));
        assert!(matches!(rounds.next(&[read("a"), read("b")]), Next::GoOn(_)));
        assert!(matches!(rounds.next(&[read("a"), read("b"), read("c")]), Next::GiveUp(text) if text.contains("investigating")));

        let mut rounds = Rounds::new("[Visual Edit] red");
        assert!(matches!(rounds.next(&[read("a")]), Next::GoOn(text) if text.starts_with("You have the selector")));
        assert!(matches!(rounds.next(&[read("a")]), Next::GiveUp(text) if text.contains("same files")));
        for tool in ["edit_file", "mcp_x_build_pdf", "build_deck"] {
            assert_eq!(rounds.next(&[(tool.into(), Value::Null)]), Next::Enough);
        }
        assert!(!made_something("rebuild_pdf") && !made_something("prewrite"));
    }

    #[test]
    fn errors_are_explained() {
        assert!(error(&json!({ "message": "quota is gone" })).1);
        assert!(error(&json!({ "statusCode": 401 })).0.starts_with("Authentication"));
        assert_eq!(error(&json!({ "message": "odd" })), ("odd".into(), false));
    }
}
