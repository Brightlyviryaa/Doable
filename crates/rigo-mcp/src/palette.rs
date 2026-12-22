//! The colors and fonts of a presentation.

use serde_json::Value;

use crate::js;

pub struct Palette {
    /// CSS values by name: `bg`, `panel`, `accent`, `accent2`, `accent3`,
    /// `text`, `sub`, `card` and `border`.
    pub colors: Vec<(&'static str, String)>,
    /// CSS font families, for titles and for text.
    pub display: String,
    pub body: String,
    pub fonts_url: String,
}

const DEFAULTS: [(&str, &str); 9] = [
    ("bg", "#0f0720"),
    ("panel", "#1a0f35"),
    ("accent", "#8b5cf6"),
    ("accent2", "#f59e0b"),
    ("accent3", "#10b981"),
    ("text", "#f8fafc"),
    ("sub", "#94a3b8"),
    ("card", "rgba(255,255,255,0.06)"),
    ("border", "rgba(255,255,255,0.18)"),
];
const DEFAULT_FONT: &str = "'Plus Jakarta Sans', sans-serif";
/// Used when a topic matches none.
const FALLBACK: &str = "venture-pulse";

fn presets() -> Vec<Value> {
    serde_json::from_str(include_str!("../assets/palettes.json")).unwrap_or_default()
}

impl Palette {
    /// What the AI designed, with defaults for what it left out. The colors
    /// and fonts may also be given without `vars` and `fonts` around them.
    pub fn custom(spec: &Value) -> Option<Self> {
        if !spec.is_object() {
            return None;
        }
        let vars = if spec["vars"].is_object() { &spec["vars"] } else { spec };
        let or = |value: &Value, default: &str| if value.is_null() { default.into() } else { js::string(value) };
        let font = |inner: &str, outer: &str| match &spec["fonts"][inner] {
            Value::Null => or(&spec[outer], DEFAULT_FONT),
            font => js::string(font),
        };
        Some(Self {
            colors: DEFAULTS.map(|(name, default)| (name, or(&vars[name], default))).into(),
            display: font("display", "displayFont"),
            body: font("body", "bodyFont"),
            fonts_url: spec["fontsUrl"].as_str().unwrap_or_default().into(),
        })
    }

    pub fn preset(id: &str) -> Option<Self> {
        presets().iter().find(|preset| preset["id"] == id).and_then(Self::custom)
    }

    /// The preset whose keywords fit the topic best.
    pub fn for_topic(topic: &str) -> Self {
        let topic = topic.to_lowercase();
        let presets = presets();
        let score = |preset: &Value| {
            let words = preset["keywords"].as_array().into_iter().flatten().filter_map(Value::as_str);
            words.filter(|word| topic.contains(word)).map(str::len).sum::<usize>()
        };
        let mut best = presets.iter().find(|preset| preset["id"] == FALLBACK);
        let mut highest = 0;
        for preset in &presets {
            let score = score(preset);
            if score > highest {
                (highest, best) = (score, Some(preset));
            }
        }
        Self::custom(best.unwrap_or(&Value::Object(Default::default()))).unwrap_or(Self {
            colors: Vec::new(),
            display: DEFAULT_FONT.into(),
            body: DEFAULT_FONT.into(),
            fonts_url: String::new(),
        })
    }

    fn css(&self, name: &str) -> &str {
        self.colors.iter().find(|(known, _)| *known == name).map_or("", |(_, color)| color)
    }

    /// A color as PowerPoint wants it. It has no names or `rgba()`, so those
    /// become black.
    pub fn hex(&self, name: &str) -> String {
        let color = self.css(name).trim_start_matches('#').to_uppercase();
        if !color.bytes().all(|b| b.is_ascii_hexdigit()) {
            return "000000".into();
        }
        match color.len() {
            6 => color,
            3 => color.chars().flat_map(|digit| [digit, digit]).collect(),
            _ => "000000".into(),
        }
    }
}

/// The first font of a CSS list, if it is in quotes.
pub fn font_name(css: &str) -> &str {
    css.split('\'').nth(1).filter(|name| !name.is_empty()).unwrap_or("Calibri")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn presets_are_readable() {
        assert_eq!(presets().len(), 8);
        for preset in presets() {
            let palette = Palette::preset(preset["id"].as_str().unwrap()).unwrap();
            for name in ["bg", "panel", "accent", "accent2", "accent3", "text", "sub"] {
                assert_eq!(palette.hex(name), preset["vars"][name].as_str().unwrap()[1..].to_uppercase());
            }
        }
    }

    #[test]
    fn colors_for_powerpoint() {
        let palette = Palette::custom(&json!({ "bg": "#fff", "text": "rgba(0,0,0,.5)", "sub": "#12345" })).unwrap();
        assert_eq!(palette.hex("bg"), "FFFFFF");
        assert_eq!(palette.hex("text"), "000000");
        assert_eq!(palette.hex("sub"), "000000");
        assert_eq!(palette.hex("accent"), "8B5CF6");
    }

    #[test]
    fn fonts() {
        for (css, name) in [("'A B', serif", "A B"), ("Inter, serif", "Calibri"), ("''", "Calibri")] {
            assert_eq!(font_name(css), name);
        }
    }
}
