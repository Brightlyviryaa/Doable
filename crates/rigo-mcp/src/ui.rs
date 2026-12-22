//! The cards shown in the chat. The host adds the theme and background, and
//! tells the card when the chat is idle.

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

use crate::js;

/// Puts values in place of `{{name}}`. Values are not searched for more.
pub fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let size = values.iter().map(|(_, value)| value.len()).sum::<usize>();
    let mut out = String::with_capacity(template.len() + size);
    let mut rest = template;
    while let Some((before, after)) = rest.split_once("{{") {
        let known = after.split_once("}}").and_then(|(name, after)| {
            let value = values.iter().find(|(known, _)| *known == name)?;
            Some((value.1, after))
        });
        out.push_str(before);
        rest = match known {
            Some((value, after)) => {
                out.push_str(value);
                after
            }
            None => {
                out.push_str("{{");
                after
            }
        };
    }
    out + rest
}

pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for char in text.chars() {
        match char {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(char),
        }
    }
    out
}

/// A string for use inside a `<script>`, which it cannot end.
pub fn script_string(text: &str) -> String {
    Value::from(text).to_string().replace('<', "\\u003c")
}

/// A name for a file: lowercase letters, digits and dashes.
pub fn slug(text: &str) -> String {
    slug_or(text, "document")
}

pub fn slug_or(text: &str, empty: &str) -> String {
    let text = text.to_lowercase();
    let words = text.split(|c: char| !c.is_ascii_lowercase() && !c.is_ascii_digit());
    let mut slug = words.filter(|word| !word.is_empty()).collect::<Vec<_>>().join("-");
    slug.truncate(50);
    if slug.is_empty() { empty.into() } else { slug }
}

/// Whether this looks like a complete HTML document.
pub fn is_page(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    let mut tags = lower.split("<html").skip(1);
    lower.contains("<!doctype") || tags.any(|rest| rest.starts_with(|c: char| c == '>' || c.is_whitespace()))
}

pub const NOT_A_PAGE: &str =
    "Error: `html` does not look like a complete HTML document. Include `<!doctype html>` and `<html>`.";

/// A document as the value of `srcdoc`.
pub fn srcdoc(html: &str) -> String {
    html.replace('&', "&amp;").replace('"', "&quot;")
}

/// Shown while the AI works. It sends `prompt` back as the next message.
pub fn building(title: &str, subtitle: &str, display: &str, prompt: &str) -> String {
    fill(
        include_str!("../assets/building.html"),
        &[
            ("title", &escape(title)),
            ("subtitle", &escape(subtitle)),
            ("display", &script_string(display)),
            ("prompt", &script_string(prompt)),
        ],
    )
}

pub struct Download<'a> {
    pub label: &'a str,
    pub name: String,
    pub mime: &'a str,
    pub data: &'a [u8],
}

pub enum Preview<'a> {
    /// A whole document, shown in a frame of its own.
    Page(&'a str),
    /// A piece of HTML for the card itself.
    Inline(&'a str),
}

pub struct Card<'a> {
    pub icon: &'a str,
    pub title: &'a str,
    pub subtitle: String,
    pub hint: &'a str,
    pub preview: Preview<'a>,
    pub downloads: Vec<Download<'a>>,
}

impl Card<'_> {
    pub fn html(&self) -> String {
        let mut downloads = String::new();
        for (index, file) in self.downloads.iter().enumerate() {
            let class = if index == 0 { "primary" } else { "secondary" };
            downloads += &format!(
                r#"<a class="dl {class}" download="{}" href="data:{};base64,"#,
                escape(&file.name),
                file.mime
            );
            STANDARD.encode_string(file.data, &mut downloads);
            let size = js::fixed(file.data.len() as f64 / 1024.0, 1);
            downloads += &format!(r#"">{} · {size} KB</a>"#, escape(file.label));
        }
        let (stage, fullscreen) = match self.preview {
            Preview::Page(html) => (
                format!(
                    r#"<div class="stage iframe-stage"><iframe class="preview" title="preview" sandbox="allow-scripts" srcdoc="{}"></iframe><div class="fade-overlay"></div></div>"#,
                    srcdoc(html)
                ),
                r#"<button class="fs" id="fs" type="button">⛶ Fullscreen</button>"#,
            ),
            Preview::Inline(html) => (format!(r#"<div class="stage html-stage">{html}</div>"#), ""),
        };
        fill(
            include_str!("../assets/result.html"),
            &[
                ("icon", self.icon),
                ("title", &escape(self.title)),
                ("title_json", &script_string(self.title)),
                ("subtitle", &escape(&self.subtitle)),
                ("hint", &escape(self.hint)),
                ("downloads", &downloads),
                ("stage", &stage),
                ("fullscreen", fullscreen),
            ],
        )
    }
}

pub fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub fn resource(uri: String, html: String) -> Value {
    json!({ "type": "resource", "resource": {
        "uri": uri, "mimeType": "text/html;profile=mcp-app", "text": html,
    }})
}

pub fn text(text: impl Into<String>) -> Value {
    json!({ "type": "text", "text": text.into() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_not_filled_again() {
        assert_eq!(fill("{{a}}-{{b}}{{c}}", &[("a", "{{b}}"), ("b", "x")]), "{{b}}-x{{c}}");
        assert_eq!(fill("{{ {{a}}", &[("a", "1")]), "{{ 1");
    }

    #[test]
    fn text_cannot_end_the_script() {
        let card = building("t", "s", "</script><script>alert(1)", "p");
        assert_eq!(card.matches("</script>").count(), 1);
    }

    #[test]
    fn slugs() {
        for (text, expected) in [("Kopi & Teh!", "kopi-teh"), ("😀", "document"), ("--a--", "a")] {
            assert_eq!(slug(text), expected);
        }
        assert_eq!(slug(&"ab ".repeat(40)).len(), 50);
    }
}
