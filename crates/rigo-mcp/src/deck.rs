//! Presentations: a web page the AI writes, and PowerPoint slides drawn from a
//! short description in one of nine layouts.

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;

use crate::{
    js,
    limits::MAX_SLIDES,
    palette::{Palette, font_name},
    pptx::{self, Bullets, Line, PLAIN, Paint, Rect, Shape, Style},
    server::{App, Outcome, build_card},
    slides,
    ui::{self, escape, fill, script_string},
};

const PPTX: &str = "application/vnd.openxmlformats-officedocument.presentationml.presentation";

pub struct Deck;

impl App for Deck {
    const NAME: &'static str = "presentation-builder";
    const TOOLS: &'static str = include_str!("../assets/deck.tools.json");

    async fn call(&self, tool: &str, args: &Value) -> Option<Outcome> {
        match tool {
            "create_presentation" => Some(create(args)),
            "build_deck" => Some(build(args)),
            "render_web_slides" => Some(render_page(args)),
            "render_deck" => Some(render_slides(args)),
            "build_presentation" => Some(quick(args)),
            _ => None,
        }
    }
}

#[derive(Default)]
pub struct Slide {
    pub layout: String,
    pub title: String,
    pub subtitle: String,
    pub bullets: Vec<String>,
}

fn topic(args: &Value) -> String {
    js::string(&args["topic"]).trim().to_owned()
}

fn topic_or_default(args: &Value) -> String {
    Some(topic(args)).filter(|topic| !topic.is_empty()).unwrap_or_else(|| "presentation".into())
}

fn slug(topic: &str) -> String {
    ui::slug_or(topic, "presentation")
}

fn given_or(value: &Value, default: impl FnOnce() -> String) -> String {
    if value.is_null() { default() } else { js::string(value) }
}

fn kilobytes(data: &[u8]) -> String {
    js::fixed(data.len() as f64 / 1024.0, 1)
}

fn data_url(mime: &str, data: &[u8]) -> String {
    let mut url = format!("data:{mime};base64,");
    STANDARD.encode_string(data, &mut url);
    url
}

fn create(args: &Value) -> Outcome {
    let topic = topic(args);
    if topic.is_empty() {
        return Err("Error: 'topic' is required.".into());
    }
    let quoted = |text: &str| text.replace('"', "\\\"");
    let mut prompt = format!("BUILD_DECK topic=\"{}\"", quoted(&topic));
    let count = &args["slideCount"];
    if js::truthy(count) {
        prompt += &format!(" slides={}", js::string(count));
    }
    for option in ["audience", "tone"] {
        if js::truthy(&args[option]) {
            prompt += &format!(" {option}=\"{}\"", quoted(&js::string(&args[option])));
        }
    }
    let count = if js::truthy(count) { js::string(count) } else { "8".into() };
    prompt.push('\n');
    prompt += &fill(
        include_str!("../assets/deck.prompt.md"),
        &[("topic", &quoted(&topic)), ("slides", &count)],
    );
    let card = fill(
        include_str!("../assets/deck.building.html"),
        &[("prompt", &script_string(&prompt)), ("topic", &script_string(&topic))],
    );
    build_card(
        Deck::NAME,
        card.trim_end().into(),
        "Build card shown. It will immediately inject a BUILD_DECK prompt back as a new \
         user turn. Reply with ONE short sentence like \"Designing your deck…\" and STOP. \
         Do NOT call other tools or write code yet — wait for the BUILD_DECK prompt to \
         arrive, then follow its instructions (narrate progress + call build_deck once).",
    )
}

fn build(args: &Value) -> Outcome {
    let topic = topic_or_default(args);
    let html = js::string(&args["html"]);
    if html.trim().is_empty() {
        return Err("Error: `html` is required (the freeform single-file HTML deck).".into());
    }
    if !ui::is_page(&html) {
        return Err(ui::NOT_A_PAGE.into());
    }
    let base = given_or(&args["fileName"], || slug(&topic));
    let (html_name, pptx_name) = (format!("{base}.html"), format!("{base}.pptx"));
    // Without a description of the slides, which some models cannot give next
    // to a whole page, there is only the page.
    let spec = &args["spec"];
    let slides = spec["slides"].as_array().filter(|slides| !slides.is_empty());
    let count = slides.map_or(0, Vec::len);
    let pptx = slides.map(|slides| from_spec(&topic, &spec["palette"], &Value::Null, slides));
    let (button, note) = match &pptx {
        Some(Ok(file)) => {
            let size = kilobytes(file);
            let (name, url) = (escape(&pptx_name), data_url(PPTX, file));
            (
                format!(r#"<a class="dl pptx" download="{name}" href="{url}" title="{size} KB">📊 Download .pptx</a>"#),
                format!(" · .pptx {size} KB"),
            )
        }
        _ => (
            r#"<span class="dl dl-disabled" title="PPTX spec not provided">📊 .pptx unavailable</span>"#.into(),
            String::new(),
        ),
    };
    let card = fill(
        include_str!("../assets/deck.result.html"),
        &[
            ("summary", &escape(&format!("Bespoke deck on \"{topic}\""))),
            ("slides", &count.to_string()),
            ("html_url", &data_url("text/html", html.as_bytes())),
            ("html_name", &escape(&html_name)),
            ("html_size", &kilobytes(html.as_bytes())),
            ("page", &ui::srcdoc(&html)),
            ("pptx_button", &button),
            ("pptx_note", &note),
        ],
    );
    let message = match pptx {
        Some(Ok(_)) => format!(
            "Deck ready: {html_name} + {pptx_name} ({count} slides). User can preview, fullscreen, or download either format from the card. Acknowledge briefly and stop."
        ),
        Some(Err(error)) => format!(
            "Deck ready: {html_name} (HTML preview + download). PPTX render failed — {error}. Acknowledge briefly, mention the PPTX issue, and stop."
        ),
        None => format!(
            "Deck ready: {html_name} (HTML preview + download). PPTX was skipped because no spec was provided — the HTML deck is fully usable. Acknowledge briefly and stop."
        ),
    };
    answer("build-deck", card, message)
}

fn answer(kind: &str, card: String, message: String) -> Outcome {
    let uri = format!("ui://{}/{kind}/{}", Deck::NAME, ui::now());
    Ok(vec![ui::resource(uri, card.trim_end().into()), ui::text(message)])
}

/// The card for a web page.
fn page_card(html: &str, name: &str, summary: &str) -> String {
    fill(
        include_str!("../assets/deck.web.html"),
        &[
            ("name", &escape(name)),
            ("size", &kilobytes(html.as_bytes())),
            ("summary", &escape(summary)),
            ("html_url", &data_url("text/html", html.as_bytes())),
            ("page", &ui::srcdoc(html)),
        ],
    )
}

/// The card for a PowerPoint file.
fn file_card(file: &[u8], name: &str, summary: &str) -> String {
    fill(
        include_str!("../assets/deck.download.html"),
        &[
            ("name", &escape(name)),
            ("size", &kilobytes(file)),
            ("summary", &escape(summary)),
            ("mime", PPTX),
            ("data", &STANDARD.encode(file)),
        ],
    )
}

fn render_page(args: &Value) -> Outcome {
    let html = js::string(&args["html"]);
    if html.trim().is_empty() {
        return Err("Error: `html` is required.".into());
    }
    if !ui::is_page(&html) {
        return Err(ui::NOT_A_PAGE.into());
    }
    let topic = topic_or_default(args);
    let name = given_or(&args["fileName"], || format!("{}.html", slug(&topic)));
    let card = page_card(&html, &name, &format!("AI-generated web deck on \"{topic}\""));
    answer(
        "render-web",
        card,
        format!(
            "Web Slides ready: {name}. User can preview, fullscreen, or download from the card. Acknowledge briefly and stop."
        ),
    )
}

fn render_slides(args: &Value) -> Outcome {
    let topic = topic_or_default(args);
    let name = given_or(&args["fileName"], || format!("{}.pptx", slug(&topic)));
    let format = given_or(&args["format"], || "pptx".into());
    if format != "pptx" {
        return Err(format!(
            "render_deck only supports format=\"pptx\" right now (got \"{format}\"). Use build_presentation for HTML web decks."
        ));
    }
    let slides = args["slides"].as_array().filter(|slides| !slides.is_empty());
    let slides = slides.ok_or("Error: `slides` must be a non-empty array.")?;
    let file = from_spec(&topic, &args["palette"], &args["paletteId"], slides)
        .map_err(|error| format!("render_deck failed: {error}"))?;
    let count = slides.len();
    let card = file_card(&file, &name, &format!("AI-designed · {count} slides on \"{topic}\""));
    answer(
        "render-deck",
        card,
        format!(
            "Presentation ready: {name} ({count} slides, {} bytes). User can download from the card. Acknowledge briefly and stop.",
            file.len()
        ),
    )
}

fn quick(args: &Value) -> Outcome {
    let topic = topic(args);
    if topic.is_empty() {
        return Err("Error: 'topic' is required.".into());
    }
    let format = given_or(&args["format"], || "pptx".into());
    let (name, count, card, can) = match format.trim() {
        "pptx" => {
            let slides = slides::outline(&topic, args);
            let file = draw(&topic, &Palette::for_topic(&topic), &slides)
                .map_err(|error| format!("PPTX generation failed: {error}"))?;
            let name = format!("{}.pptx", slug(&topic));
            let card = file_card(&file, &name, &format!("{} slides on \"{topic}\"", slides.len()));
            (name, slides.len(), card, "download")
        }
        "html" => {
            let (html, count) = slides::page(&topic, args);
            let name = format!("{}.html", slug(&topic));
            let summary = format!("{count} slides on \"{topic}\" · keyboard-navigable web deck");
            let card = page_card(&html, &name, &summary);
            (name, count, card, "download / preview")
        }
        other => return Err(format!("Unknown format \"{other}\". Use pptx or html.")),
    };
    answer(
        "download",
        card,
        format!(
            "Quick deck ready: {name} ({count} slides). User can {can} from the card. Acknowledge briefly and stop."
        ),
    )
}

/// A PowerPoint file from what the AI described.
fn from_spec(topic: &str, palette: &Value, preset: &Value, slides: &[Value]) -> Result<Vec<u8>, String> {
    let palette = Palette::custom(palette)
        .or_else(|| Palette::preset(preset.as_str()?))
        .unwrap_or_else(|| Palette::for_topic(topic));
    let last = slides.len() - 1;
    let text = |value: &Value| if js::truthy(value) { js::string(value) } else { String::new() };
    let slides = slides.iter().enumerate().map(|(index, slide)| Slide {
        layout: match text(&slide["layout"]) {
            layout if !layout.is_empty() => layout,
            _ if index == 0 => "cover".into(),
            _ if index == last => "closing".into(),
            _ => "twoCol".into(),
        },
        title: text(&slide["title"]),
        subtitle: text(&slide["subtitle"]),
        bullets: slide["bullets"].as_array().into_iter().flatten().map(js::string).collect(),
    });
    draw(topic, &palette, &slides.collect::<Vec<_>>())
}

struct Look {
    background: String,
    panel: String,
    accents: [String; 3],
    text: String,
    sub: String,
    heading: String,
    body: String,
    total: usize,
}

fn draw(topic: &str, palette: &Palette, slides: &[Slide]) -> Result<Vec<u8>, String> {
    if slides.len() > MAX_SLIDES {
        return Err(format!("more than {MAX_SLIDES} slides"));
    }
    let look = Look {
        background: palette.hex("bg"),
        panel: palette.hex("panel"),
        accents: ["accent", "accent2", "accent3"].map(|name| palette.hex(name)),
        text: palette.hex("text"),
        sub: palette.hex("sub"),
        heading: font_name(&palette.display).into(),
        body: font_name(&palette.body).into(),
        total: slides.len(),
    };
    let drawn: Vec<_> = slides.iter().enumerate().map(|(index, slide)| look.slide(topic, index, slide)).collect();
    pptx::write(topic, &drawn)
}

/// The number a slide is about, such as `87%` or `$1.25M`.
fn number(text: &str) -> Option<&str> {
    let words = text.split_whitespace().map(|word| {
        word.trim_start_matches(['(', '"', '\'', '“'])
            .trim_end_matches([')', '"', '\'', '”', '.', ',', ';', ':', '!', '?'])
    });
    let is_number = |word: &&str| {
        word.contains(|c: char| c.is_ascii_digit()) && !word.starts_with('#') && word.chars().count() <= 8
    };
    let numbers: Vec<_> = words.filter(is_number).collect();
    let with_unit = numbers.iter().find(|word| word.contains(['%', '$', '€', '£', '+']));
    with_unit.or(numbers.first()).copied()
}

const fn faint(color: &str, transparency: u32, width: f64, line: u32) -> (Option<Paint<'_>>, Line<'_>) {
    (Some(Paint(color, transparency)), Line { paint: Paint(color, line), width })
}

impl Look {
    fn title(&self, size: u32) -> Style<'_> {
        Style { font: &self.heading, size, bold: true, color: &self.text, ..Style::default() }
    }

    fn plain(&self, size: u32) -> Style<'_> {
        Style { font: &self.body, size, color: &self.text, ..Style::default() }
    }

    fn block(&self, out: &mut pptx::Slide, shape: Shape, at: Rect, color: &str) {
        out.shape(shape, at, Some(Paint(color, 0)), PLAIN);
    }

    fn orb(&self, out: &mut pptx::Slide, at: Rect, color: &str, transparency: u32) {
        let (fill, line) = faint(color, transparency, 1.0, 100);
        out.shape(Shape::Ellipse, at, fill, line);
    }

    fn slide(&self, topic: &str, index: usize, slide: &Slide) -> pptx::Slide {
        let mut out = pptx::Slide::new(&self.background);
        match &*slide.layout {
            "cover" => self.cover(&mut out, slide),
            "closing" => self.closing(&mut out, slide),
            layout => {
                self.orb(&mut out, [-2.0, -2.0, 6.0, 6.0], &self.accents[0], 88);
                self.orb(&mut out, [10.0, 5.0, 5.0, 5.0], &self.accents[2], 90);
                match layout {
                    "stat" => self.stat(&mut out, slide),
                    "cards" => self.cards(&mut out, slide),
                    "timeline" => self.timeline(&mut out, slide),
                    "quote" => self.quote(&mut out, slide, topic),
                    "compare" => self.compare(&mut out, slide),
                    "takeaways" => self.takeaways(&mut out, slide),
                    _ => self.two_columns(&mut out, slide),
                }
                let page = format!("{} / {}", index + 1, self.total);
                let style = Style { bold: false, color: &self.sub, align: "r", ..self.title(10) };
                out.text(&page, [12.0, 7.05, 1.1, 0.3], style);
                out.text("DOABLE", [0.5, 7.05, 3.0, 0.3], Style { spacing: 4, ..self.accent(10, 0) });
            }
        }
        out
    }

    fn accent(&self, size: u32, which: usize) -> Style<'_> {
        Style { color: &self.accents[which], ..self.title(size) }
    }

    fn cover(&self, out: &mut pptx::Slide, slide: &Slide) {
        self.orb(out, [-3.0, -3.0, 9.0, 9.0], &self.accents[0], 75);
        self.orb(out, [8.0, 4.0, 8.0, 8.0], &self.accents[1], 82);
        self.block(out, Shape::Rect, [0.6, 0.6, 2.4, 0.05], &self.accents[0]);
        let tag = format!("PRESENTATION · {} SLIDES", self.total);
        out.text(&tag, [0.6, 0.75, 8.0, 0.4], Style { spacing: 6, ..self.accent(12, 0) });
        out.text(&slide.title, [0.6, 2.0, 12.1, 3.2], Style { top: true, ..self.title(64) });
        if !slide.subtitle.is_empty() {
            out.text(&slide.subtitle, [0.6, 5.3, 11.0, 1.0], Style { color: &self.sub, ..self.plain(20) });
        }
        self.block(out, Shape::Rect, [0.0, 7.3, 13.33, 0.2], &self.accents[0]);
    }

    fn closing(&self, out: &mut pptx::Slide, slide: &Slide) {
        let center = |style| Style { align: "ctr", ..style };
        out.text("FIN", [0.0, 0.5, 13.33, 7.0], center(Style { color: &self.panel, ..self.title(380) }));
        self.block(out, Shape::Rect, [0.0, 0.0, 13.33, 0.2], &self.accents[1]);
        out.text(&slide.title, [0.6, 2.4, 12.1, 1.6], center(self.title(80)));
        out.text(&slide.subtitle, [0.6, 4.4, 12.1, 1.0], center(Style { color: &self.sub, ..self.plain(22) }));
        let pill = [5.6, 5.7, 2.1, 0.7];
        self.block(out, Shape::Round(0.35), pill, &self.accents[0]);
        let style = Style { color: &self.background, spacing: 4, ..self.title(14) };
        out.text("THANK YOU", pill, center(style));
    }

    fn two_columns(&self, out: &mut pptx::Slide, slide: &Slide) {
        self.block(out, Shape::Rect, [0.5, 1.0, 0.08, 5.5], &self.accents[0]);
        out.text(&slide.title, [0.85, 0.7, 11.5, 1.0], self.title(36));
        let (fill, line) = faint(&self.accents[0], 88, 1.0, 60);
        out.shape(Shape::Round(0.15), [6.6, 1.9, 6.2, 4.6], fill, line);
        let bullets = Bullets { code: "25CF", after: 10 };
        out.list(&slide.bullets, [6.95, 2.2, 5.6, 4.0], Style { top: true, ..self.plain(18) }, &bullets);
        let lead = slide.bullets.first().map_or("", String::as_str);
        out.text(lead, [0.85, 2.0, 5.5, 4.5], Style { top: true, color: &self.sub, ..self.plain(24) });
    }

    fn stat(&self, out: &mut pptx::Slide, slide: &Slide) {
        out.text(&slide.title, [0.85, 0.7, 11.5, 0.8], self.title(28));
        let label = slide.bullets.first().filter(|label| !label.is_empty()).unwrap_or(&slide.title);
        match slide.bullets.first().and_then(|label| number(label)) {
            Some(number) => {
                let size = 160.min(640 / number.chars().count() as u32);
                out.text(number, [0.85, 1.9, 7.0, 3.5], Style { top: true, ..self.accent(size, 0) });
                out.text(label, [0.85, 5.4, 7.0, 1.2], Style { color: &self.sub, ..self.plain(20) });
            }
            None => out.text(label, [0.85, 1.9, 7.0, 4.7], Style { top: true, ..self.accent(48, 0) }),
        }
        for (index, bullet) in slide.bullets.iter().skip(1).take(3).enumerate() {
            let down = index as f64 * 1.55;
            let (fill, line) = faint(&self.accents[1], 88, 1.0, 60);
            out.shape(Shape::Round(0.12), [8.2, 1.9 + down, 4.6, 1.35], fill, line);
            out.text(&format!("0{}", index + 1), [8.4, 2.0 + down, 0.8, 0.4], self.accent(14, 1));
            out.text(bullet, [8.4, 2.4 + down, 4.3, 0.85], Style { top: true, ..self.plain(14) });
        }
    }

    fn cards(&self, out: &mut pptx::Slide, slide: &Slide) {
        out.text(&slide.title, [0.85, 0.7, 11.5, 0.8], self.title(32));
        for (index, (bullet, color)) in slide.bullets.iter().zip(&self.accents).enumerate() {
            let x = 0.85 + index as f64 * 4.05;
            let (fill, line) = faint(color, 84, 1.5, 50);
            out.shape(Shape::Round(0.15), [x, 2.0, 3.85, 4.5], fill, line);
            let bubble = [x + 0.3, 2.3, 0.7, 0.7];
            self.block(out, Shape::Ellipse, bubble, color);
            let style = Style { color: &self.background, align: "ctr", ..self.title(22) };
            out.text(&(index + 1).to_string(), bubble, style);
            out.text(bullet, [x + 0.3, 3.3, 3.25, 3.0], Style { top: true, ..self.plain(16) });
        }
    }

    fn timeline(&self, out: &mut pptx::Slide, slide: &Slide) {
        out.text(&slide.title, [0.85, 0.7, 11.5, 0.8], self.title(32));
        let axis = 4.0;
        let accent = Paint(&self.accents[0], 0);
        out.shape(Shape::Line, [0.85, axis, 11.6, 0.0], None, Line { paint: accent, width: 2.0 });
        let items = &slide.bullets[..slide.bullets.len().min(4)];
        let step = 11.6 / items.len().max(1) as f64;
        for (index, bullet) in items.iter().enumerate() {
            let x = 0.85 + step * (index as f64 + 0.5);
            let edge = Line { paint: Paint(&self.background, 0), width: 2.0 };
            out.shape(Shape::Ellipse, [x - 0.18, axis - 0.18, 0.36, 0.36], Some(accent), edge);
            let label = Style { align: "ctr", spacing: 4, ..self.accent(12, 0) };
            out.text(&format!("STEP {:02}", index + 1), [x - 1.2, axis - 1.4, 2.4, 0.4], label);
            let style = Style { align: "ctr", top: true, ..self.plain(14) };
            out.text(bullet, [x - 1.3, axis + 0.4, 2.6, 2.4], style);
        }
    }

    fn quote(&self, out: &mut pptx::Slide, slide: &Slide, topic: &str) {
        out.text("\u{201C}", [0.5, 0.0, 6.0, 5.0], self.accent(400, 0));
        let quote = slide.bullets.first().filter(|quote| !quote.is_empty()).cloned();
        let quote = quote.unwrap_or_else(|| format!("What if {topic} could change everything?"));
        let style = Style { bold: false, italic: true, top: true, ..self.title(36) };
        out.text(&quote, [1.5, 2.5, 10.5, 2.5], style);
        self.block(out, Shape::Rect, [1.5, 5.4, 0.4, 0.04], &self.accents[1]);
        let style = Style { color: &self.sub, spacing: 3, ..self.plain(16) };
        out.text(&slide.title, [2.0, 5.25, 8.0, 0.4], style);
    }

    fn compare(&self, out: &mut pptx::Slide, slide: &Slide) {
        out.text(&slide.title, [0.85, 0.7, 11.5, 0.8], self.title(32));
        let (before, after) = slide.bullets.split_at(slide.bullets.len().div_ceil(2));
        for (which, (name, items, x)) in [("BEFORE", before, 0.85), ("AFTER", after, 6.83)].into_iter().enumerate() {
            if which == 1 {
                let versus = [6.41, 4.05, 0.5, 0.5];
                self.block(out, Shape::Ellipse, versus, &self.accents[1]);
                let style = Style { color: &self.background, align: "ctr", ..self.title(12) };
                out.text("VS", versus, style);
            }
            let (fill, line) = faint(&self.accents[which], 86, 1.5, 50);
            out.shape(Shape::Round(0.15), [x, 2.0, 5.65, 4.5], fill, line);
            out.text(name, [x + 0.2, 2.2, 5.0, 0.5], Style { spacing: 4, ..self.accent(14, which) });
            let bullets = Bullets { code: "2022", after: 8 };
            out.list(items, [x + 0.2, 2.9, 5.25, 3.4], Style { top: true, ..self.plain(16) }, &bullets);
        }
    }

    fn takeaways(&self, out: &mut pptx::Slide, slide: &Slide) {
        out.text("KEY TAKEAWAYS", [0.85, 0.7, 11.5, 0.4], Style { spacing: 6, ..self.accent(12, 0) });
        out.text(&slide.title, [0.85, 1.1, 11.5, 0.8], self.title(32));
        for (index, bullet) in slide.bullets.iter().take(4).enumerate() {
            let y = 2.4 + index as f64 * 1.05;
            self.block(out, Shape::Rect, [0.85, y, 0.08, 0.85], &self.accents[0]);
            out.text(&(index + 1).to_string(), [1.1, y, 0.8, 0.85], self.accent(36, 1));
            out.text(bullet, [2.0, y, 10.5, 0.85], self.plain(18));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::number;

    #[test]
    fn numbers_come_from_the_text() {
        for (text, expected) in [
            ("Naik 87% di 2026", Some("87%")),
            ("In 2026 we made ($1.25M).", Some("$1.25M")),
            ("5 cities", Some("5")),
            ("Insight #3 about coffee", None),
            ("No number", None),
            ("", None),
        ] {
            assert_eq!(number(text), expected, "{text}");
        }
    }
}
