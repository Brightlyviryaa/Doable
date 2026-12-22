//! The presentation made without the AI: a fixed outline about a topic, as a
//! web page or as slides for `deck`.

use chrono::Datelike;
use serde_json::Value;

use crate::{
    deck::Slide,
    js,
    palette::Palette,
    ui::{escape, fill},
};

const LAYOUTS: [&str; 7] = ["split", "cards", "stat", "quote", "timeline", "compare", "takeaways"];
const TITLES: [&str; 6] =
    ["Why this matters", "The opportunity", "How it works", "Key benefits", "Roadmap", "Next steps"];

/// A layout for every slide. The count includes the first and the last.
fn plan(count: &Value) -> Vec<&'static str> {
    let count = count.as_f64().map_or(5, |count| count.floor().clamp(3.0, 12.0) as usize);
    let middle = LAYOUTS.iter().cycle().take(count - 2);
    ["cover"].iter().chain(middle).chain(&["closing"]).copied().collect()
}

pub fn outline(topic: &str, args: &Value) -> Vec<Slide> {
    let given = |name: &str| Some(js::string(&args[name])).filter(|text| !text.is_empty());
    let (audience, tone) = (given("audience"), given("tone"));
    let layouts = plan(&args["slideCount"]);
    let last = layouts.len() - 1;
    let slide = |(index, layout): (usize, &str)| {
        let mut slide = Slide { layout: layout.into(), ..Slide::default() };
        if index == 0 {
            slide.title = topic.into();
            let audience = audience.as_ref().map(|audience| format!("For {audience}."));
            let tone = tone.as_ref().map(|tone| format!("Tone: {tone}."));
            slide.subtitle = audience.into_iter().chain(tone).collect::<Vec<_>>().join(" ");
        } else if index == last {
            slide.title = "Let's discuss".into();
            slide.subtitle = format!("Questions about \"{topic}\"?");
        } else {
            slide.title = TITLES[(index - 1) % TITLES.len()].into();
            slide.bullets = vec![
                format!("Insight #{index} about {topic}"),
                format!("Why this matters to {}", audience.as_deref().unwrap_or("the audience")),
                "One concrete example or story".into(),
            ];
        }
        slide
    };
    layouts.into_iter().enumerate().map(slide).collect()
}

/// The page, and how many slides it has.
pub fn page(topic: &str, args: &Value) -> (String, usize) {
    let layouts = plan(&args["slideCount"]);
    let count = layouts.len().to_string();
    let palette = Palette::for_topic(topic);
    let (audience, tone) = (js::string(&args["audience"]), js::string(&args["tone"]));
    let subtitle = if audience.is_empty() {
        "A focused look at what matters and what to do next.".into()
    } else {
        format!("Crafted for {audience}.")
    };
    let tone = if tone.is_empty() { tone } else { format!(" <em>{} tone.</em>", escape(&tone)) };
    let year = chrono::Utc::now().year().to_string();
    let topic_html = escape(topic);
    let section = |(index, layout): (usize, &&str)| {
        // Each layout follows a comment with its name.
        let mark = format!("<!-- {layout} -->");
        let template = include_str!("../assets/slides.html").split_once(&mark).map_or("", |(_, rest)| rest);
        let template = template.split("<!-- ").next().unwrap_or_default();
        let inner = fill(
            template,
            &[
                ("topic", &topic_html),
                ("topic_upper", &escape(&topic.to_uppercase())),
                ("slides", &count),
                ("subtitle", &escape(&subtitle)),
                ("tone", &tone),
                ("year", &year),
                ("number", &format!("{index:02}")),
            ],
        );
        format!(r#"<section class="slide layout-{layout}" data-i="{index}">{inner}</section>"#)
    };
    let sections = layouts.iter().enumerate().map(section).collect::<Vec<_>>().join("\n");
    let mut values = vec![
        ("topic", &*topic_html),
        ("slides", &count),
        ("sections", &sections),
        ("fonts_url", &palette.fonts_url),
        ("display", &palette.display),
        ("body", &palette.body),
    ];
    values.extend(palette.colors.iter().map(|(name, color)| (*name, &**color)));
    (fill(include_str!("../assets/slides.page.html"), &values).trim_end().into(), layouts.len())
}
