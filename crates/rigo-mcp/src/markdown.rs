use comrak::{Options, markdown_to_html};
use serde_json::Value;

use crate::{
    js,
    server::{App, Outcome, build_card, headline},
    ui::{self, Card, Download, Preview, escape, fill},
};

pub struct Markdown;

impl App for Markdown {
    const NAME: &'static str = "markdown-builder";
    const TOOLS: &'static str = include_str!("../assets/markdown.tools.json");

    async fn call(&self, tool: &str, args: &Value) -> Option<Outcome> {
        match tool {
            "create_markdown" => Some(create(args)),
            "build_markdown" => Some(build(args)),
            _ => None,
        }
    }
}

/// How many words to ask for.
pub fn words(length: &Value) -> &'static str {
    match length.as_str() {
        Some("short") => "400-700",
        Some("long") => "2000-3500",
        _ => "900-1500",
    }
}

fn create(args: &Value) -> Outcome {
    let topic = js::string(&args["topic"]).trim().to_owned();
    if topic.is_empty() {
        return Err("Error: 'topic' is required.".into());
    }
    let medium = Value::from("medium");
    let length = if js::truthy(&args["length"]) { &args["length"] } else { &medium };
    let options = [
        ("topic", &Value::from(&*topic)),
        ("audience", &args["audience"]),
        ("tone", &args["tone"]),
        ("length", length),
    ];
    let prompt = headline("BUILD_MARKDOWN", &options)
        + "\n"
        + &fill(
            include_str!("../assets/markdown.prompt.md"),
            &[("topic", &topic.replace('"', "\\\"")), ("words", words(length))],
        );
    let card = ui::building(
        "Drafting your document…",
        "Warming up — researching your topic.",
        &format!("📝 Writing a markdown document about \"{topic}\"…"),
        &prompt,
    );
    build_card(
        Markdown::NAME,
        card,
        "Build card shown. It will inject a BUILD_MARKDOWN prompt back as a new user turn. \
         Reply with ONE short sentence like \"Drafting your document…\" and STOP. \
         DO NOT call write_file, create_file, edit_file, str_replace, or any other tool — \
         the next user turn will arrive automatically. \
         Wait for the BUILD_MARKDOWN prompt to arrive, then narrate progress and call \
         build_markdown once.",
    )
}

/// The facts about the document that go on top of the file.
fn frontmatter(facts: &Value) -> String {
    if !facts.is_object() && !facts.is_array() {
        return String::new();
    }
    let quoted = |value: &Value| Value::from(js::string(value)).to_string();
    let mut out = String::from("---\n");
    for key in ["title", "date", "author"] {
        if js::truthy(&facts[key]) {
            out += &format!("{key}: {}\n", quoted(&facts[key]));
        }
    }
    if let Some(tags) = facts["tags"].as_array().filter(|tags| !tags.is_empty()) {
        out += "tags:\n";
        for tag in tags {
            out += &format!("  - {}\n", quoted(tag));
        }
    }
    out + "---\n"
}

fn preview(content: &str, title: &str) -> String {
    let mut options = Options::default();
    options.extension.table = true;
    options.extension.strikethrough = true;
    options.extension.autolink = true;
    options.extension.tasklist = true;
    // The page is shown in a sandboxed frame, where HTML may stay as it is.
    options.render.r#unsafe = true;
    fill(
        include_str!("../assets/markdown.html"),
        &[("title", &escape(title)), ("body", &markdown_to_html(content, &options))],
    )
}

fn build(args: &Value) -> Outcome {
    let topic = js::string(&args["topic"]).trim().to_owned();
    let topic = if topic.is_empty() { "document".into() } else { topic };
    let content = js::string(&args["content"]);
    let content = content.trim();
    if content.is_empty() {
        return Err("Error: `content` is required (the complete markdown body).".into());
    }
    let base = match &args["fileName"] {
        Value::Null => ui::slug(&topic),
        name => js::string(name),
    };
    let facts = &args["frontmatter"];
    let title = if js::truthy(&facts["title"]) { js::string(&facts["title"]) } else { topic.clone() };
    let file = frontmatter(facts) + content;
    let html = preview(content, &title);
    let words = content.split_whitespace().count();
    let lines = content.split('\n').count();
    let card = Card {
        icon: "📝",
        title: &format!("{base}.md"),
        subtitle: format!("{words} words · {lines} lines · \"{topic}\""),
        hint: "Markdown preview · download .md or rendered .html",
        preview: Preview::Page(&html),
        downloads: vec![
            Download {
                label: "📥 Download .md",
                name: format!("{base}.md"),
                mime: "text/markdown;charset=utf-8",
                data: file.as_bytes(),
            },
            Download {
                label: "🌐 Download .html",
                name: format!("{base}.html"),
                mime: "text/html;charset=utf-8",
                data: html.as_bytes(),
            },
        ],
    };
    Ok(vec![
        ui::resource(format!("ui://markdown-builder/build/{}", ui::now()), card.html()),
        ui::text(format!(
            "Markdown ready: {base}.md ({words} words). User can preview, fullscreen, or download .md / .html from the card. Acknowledge briefly and stop."
        )),
    ])
}
