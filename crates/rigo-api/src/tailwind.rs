//! Tailwind's classes for what the visual editor sets.

use std::{ops::ControlFlow, sync::LazyLock};

use regex::Regex;

/// The classes for one property of CSS.
struct Rule {
    prefix: &'static str,
    /// Values with a class of their own, as `value=class` or `value` if they are called the same.
    words: &'static str,
    /// Further classes of the property.
    also: &'static str,
    /// Any other value goes in brackets.
    open: bool,
    /// All classes with the prefix are for this property.
    whole: bool,
}

const SPACING: &str = "0=0 0px=0 1px=px";
const STEPS: [f64; 33] = [
    0.5, 1.0, 1.5, 2.0, 2.5, 3.0, 3.5, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0, 14.0, 16.0, 20.0, 24.0, 28.0,
    32.0, 36.0, 40.0, 44.0, 48.0, 52.0, 56.0, 60.0, 64.0, 72.0, 80.0, 96.0,
];
const SIZES: &str = "auto 100%=full min-content=min max-content=max fit-content=fit 50%=1/2 33.333333%=1/3 \
    66.666667%=2/3 25%=1/4 75%=3/4 20%=1/5 40%=2/5 60%=3/5 80%=4/5 16.666667%=1/6 83.333333%=5/6";
const LIMITS: &str = "100%=full min-content=min max-content=max fit-content=fit";
const WIDEST: &str = "none 320px=xs 384px=sm 448px=md 512px=lg 576px=xl 672px=2xl 768px=3xl 896px=4xl 1024px=5xl \
    1152px=6xl 1280px=7xl 65ch=prose";
const RADIUS: &str = "0=none 0px=none 2px=sm 4px= 6px=md 8px=lg 12px=xl 16px=2xl 24px=3xl 9999px=full 50%=full";
const ALIGN: &str = "flex-start=start start center flex-end=end end stretch baseline";
const OVERFLOW: &str = "auto hidden visible scroll clip";
const COLORS: &str = "transparent inherit currentColor=current currentcolor=current";

const PALETTE: [(&str, &str); 22] = [
    ("slate", "f8fafc f1f5f9 e2e8f0 cbd5e1 94a3b8 64748b 475569 334155 1e293b 0f172a 020617"),
    ("gray", "f9fafb f3f4f6 e5e7eb d1d5db 9ca3af 6b7280 4b5563 374151 1f2937 111827 030712"),
    ("zinc", "fafafa f4f4f5 e4e4e7 d4d4d8 a1a1aa 71717a 52525b 3f3f46 27272a 18181b 09090b"),
    ("neutral", "fafafa f5f5f5 e5e5e5 d4d4d4 a3a3a3 737373 525252 404040 262626 171717 0a0a0a"),
    ("stone", "fafaf9 f5f5f4 e7e5e4 d6d3d1 a8a29e 78716c 57534e 44403c 292524 1c1917 0c0a09"),
    ("red", "fef2f2 fee2e2 fecaca fca5a5 f87171 ef4444 dc2626 b91c1c 991b1b 7f1d1d 450a0a"),
    ("orange", "fff7ed ffedd5 fed7aa fdba74 fb923c f97316 ea580c c2410c 9a3412 7c2d12 431407"),
    ("amber", "fffbeb fef3c7 fde68a fcd34d fbbf24 f59e0b d97706 b45309 92400e 78350f 451a03"),
    ("yellow", "fefce8 fef9c3 fef08a fde047 facc15 eab308 ca8a04 a16207 854d0e 713f12 422006"),
    ("lime", "f7fee7 ecfccb d9f99d bef264 a3e635 84cc16 65a30d 4d7c0f 3f6212 365314 1a2e05"),
    ("green", "f0fdf4 dcfce7 bbf7d0 86efac 4ade80 22c55e 16a34a 15803d 166534 14532d 052e16"),
    ("emerald", "ecfdf5 d1fae5 a7f3d0 6ee7b7 34d399 10b981 059669 047857 065f46 064e3b 022c22"),
    ("teal", "f0fdfa ccfbf1 99f6e4 5eead4 2dd4bf 14b8a6 0d9488 0f766e 115e59 134e4a 042f2e"),
    ("cyan", "ecfeff cffafe a5f3fc 67e8f9 22d3ee 06b6d4 0891b2 0e7490 155e75 164e63 083344"),
    ("sky", "f0f9ff e0f2fe bae6fd 7dd3fc 38bdf8 0ea5e9 0284c7 0369a1 075985 0c4a6e 082f49"),
    ("blue", "eff6ff dbeafe bfdbfe 93c5fd 60a5fa 3b82f6 2563eb 1d4ed8 1e40af 1e3a8a 172554"),
    ("indigo", "eef2ff e0e7ff c7d2fe a5b4fc 818cf8 6366f1 4f46e5 4338ca 3730a3 312e81 1e1b4b"),
    ("violet", "f5f3ff ede9fe ddd6fe c4b5fd a78bfa 8b5cf6 7c3aed 6d28d9 5b21b6 4c1d95 2e1065"),
    ("purple", "faf5ff f3e8ff e9d5ff d8b4fe c084fc a855f7 9333ea 7e22ce 6b21a8 581c87 3b0764"),
    ("fuchsia", "fdf4ff fae8ff f5d0fe f0abfc e879f9 d946ef c026d3 a21caf 86198f 701a75 4a044e"),
    ("pink", "fdf2f8 fce7f3 fbcfe8 f9a8d4 f472b6 ec4899 db2777 be185d 9d174d 831843 500724"),
    ("rose", "fff1f2 ffe4e6 fecdd3 fda4af fb7185 f43f5e e11d48 be123c 9f1239 881337 4c0519"),
];
const SHADES: [u16; 11] = [50, 100, 200, 300, 400, 500, 600, 700, 800, 900, 950];
/// How far a color may be from one of Tailwind to be that one.
const NEAR: i32 = 10;

fn rule(property: &str) -> Option<Rule> {
    let rule = |prefix, words| Rule { prefix, words, also: "", open: false, whole: false };
    let open = |prefix, words| Rule { open: true, ..rule(prefix, words) };
    let whole = |prefix, words| Rule { whole: true, ..open(prefix, words) };
    Some(match property {
        "fontSize" => {
            let words = "12px=xs 14px=sm 16px=base 18px=lg 20px=xl 24px=2xl 30px=3xl 36px=4xl 48px=5xl 60px=6xl \
                72px=7xl 96px=8xl 128px=9xl";
            open("text-", words)
        }
        "fontWeight" => {
            let words = "100=thin 200=extralight 300=light 400=normal 500=medium 600=semibold 700=bold 800=extrabold \
                900=black thin extralight light normal medium semibold bold extrabold black";
            open("font-", words)
        }
        "fontStyle" => rule("", "italic normal=not-italic"),
        "textDecoration" | "textDecorationLine" => rule("", "underline overline line-through none=no-underline"),
        "textTransform" => rule("", "uppercase lowercase capitalize none=normal-case"),
        "textAlign" => rule("text-", "left center right justify start end"),
        "lineHeight" => {
            let words = "1=none 1.25=tight 1.375=snug 1.5=normal 1.625=relaxed 2=loose 12px=3 16px=4 20px=5 24px=6 \
                28px=7 32px=8 36px=9 40px=10";
            whole("leading-", words)
        }
        "letterSpacing" => {
            let words = "-0.05em=tighter -0.025em=tight normal 0=normal 0em=normal 0px=normal 0.025em=wide \
                0.05em=wider 0.1em=widest";
            whole("tracking-", words)
        }
        "color" => open("text-", COLORS),
        "backgroundColor" => open("bg-", COLORS),
        "borderColor" => open("border-", COLORS),
        "borderWidth" => open("border-", "0 0px=0 1px= 2px=2 4px=4 8px=8"),
        "borderStyle" => rule("border-", "solid dashed dotted double none hidden"),
        "borderRadius" => open("rounded-", RADIUS),
        "borderTopLeftRadius" => whole("rounded-tl-", RADIUS),
        "borderTopRightRadius" => whole("rounded-tr-", RADIUS),
        "borderBottomLeftRadius" => whole("rounded-bl-", RADIUS),
        "borderBottomRightRadius" => whole("rounded-br-", RADIUS),
        "display" => {
            let words = "block inline-block inline flex inline-flex grid inline-grid hidden none=hidden table table-row \
                table-cell contents list-item flow-root";
            rule("", words)
        }
        "flexDirection" => rule("flex-", "row row-reverse column=col column-reverse=col-reverse"),
        "flexWrap" => rule("flex-", "wrap nowrap wrap-reverse"),
        "alignItems" => whole("items-", ALIGN),
        "justifyContent" => {
            let words = "flex-start=start start center flex-end=end end space-between=between space-around=around \
                space-evenly=evenly";
            whole("justify-", words)
        }
        "alignSelf" => Rule { open: false, ..whole("self-", "auto flex-start=start start center flex-end=end end stretch baseline") },
        "opacity" => whole("opacity-", ""),
        "position" => rule("", "static fixed absolute relative sticky"),
        "overflow" => rule("overflow-", OVERFLOW),
        "overflowX" => rule("overflow-x-", OVERFLOW),
        "overflowY" => rule("overflow-y-", OVERFLOW),
        "width" => whole("w-", "100vw=screen"),
        "height" => whole("h-", "100vh=screen"),
        "minWidth" => whole("min-w-", LIMITS),
        "minHeight" => whole("min-h-", "100vh=screen"),
        "maxWidth" => whole("max-w-", WIDEST),
        "maxHeight" => whole("max-h-", "none 100vh=screen"),
        "zIndex" => whole("z-", "0 10 20 30 40 50 auto"),
        "objectFit" => rule("object-", "contain cover fill none scale-down"),
        "cursor" => {
            whole("cursor-", "auto default pointer wait text move help not-allowed none crosshair grab grabbing")
        }
        "flexGrow" => open("grow-", "0 1="),
        "flexShrink" => open("shrink-", "0 1="),
        "flexBasis" => whole("basis-", "auto 100%=full"),
        "whiteSpace" => {
            Rule { open: false, ..whole("whitespace-", "normal nowrap pre pre-line pre-wrap break-spaces") }
        }
        "wordBreak" => rule("break-", "break-all=all keep-all=keep normal"),
        "overflowWrap" => rule("break-", "break-word=words normal"),
        "boxShadow" => Rule { also: "1= xs sm md lg xl 2xl inner", ..open("shadow-", "none") },
        "transitionProperty" => {
            Rule { also: "1= colors", ..rule("transition-", "none all opacity box-shadow=shadow transform") }
        }
        "gridTemplateColumns" => whole("grid-cols-", "none subgrid"),
        "gridTemplateRows" => whole("grid-rows-", "none subgrid"),
        "gridColumn" => whole("col-", ""),
        "gridRow" => whole("row-", ""),
        "padding" => whole("p-", SPACING),
        "paddingTop" => whole("pt-", SPACING),
        "paddingRight" => whole("pr-", SPACING),
        "paddingBottom" => whole("pb-", SPACING),
        "paddingLeft" => whole("pl-", SPACING),
        "paddingInline" => whole("px-", SPACING),
        "paddingBlock" => whole("py-", SPACING),
        "margin" => whole("m-", "auto"),
        "marginTop" => whole("mt-", "auto"),
        "marginRight" => whole("mr-", "auto"),
        "marginBottom" => whole("mb-", "auto"),
        "marginLeft" => whole("ml-", "auto"),
        "marginInline" => whole("mx-", "auto"),
        "marginBlock" => whole("my-", "auto"),
        "gap" => whole("gap-", SPACING),
        "rowGap" => whole("gap-y-", SPACING),
        "columnGap" => whole("gap-x-", SPACING),
        "top" => whole("top-", "auto"),
        "right" => whole("right-", "auto"),
        "bottom" => whole("bottom-", "auto"),
        "left" => whole("left-", "auto"),
        "inset" => whole("inset-", "auto"),
        _ => return None,
    })
}

/// Whether the property is measured in steps of a quarter rem.
fn is_spacing(property: &str) -> bool {
    let sides = ["gap", "rowGap", "columnGap", "top", "right", "bottom", "left", "inset", "flexBasis"];
    property.starts_with("padding") || property.starts_with("margin") || is_size(property) || sides.contains(&property)
}

fn is_size(property: &str) -> bool {
    matches!(property, "width" | "height" | "minWidth" | "minHeight" | "maxWidth" | "maxHeight")
}

fn is_color(property: &str) -> bool {
    matches!(property, "color" | "backgroundColor" | "borderColor")
}

fn pairs(words: &str) -> impl Iterator<Item = (&str, &str)> {
    words.split_whitespace().map(|word| word.split_once('=').unwrap_or((word, word)))
}

fn join(prefix: &str, name: &str) -> String {
    if name.is_empty() { prefix.trim_end_matches('-').into() } else { format!("{prefix}{name}") }
}

/// Lengths in rem as pixels, as both have the same classes.
fn in_pixels(value: &str) -> String {
    let rem = value.strip_suffix("rem").and_then(|number| number.parse::<f64>().ok());
    rem.map_or_else(|| value.into(), |rem| format!("{}px", rem * 16.0))
}

/// The class that gives a property this value, if there is one.
pub fn class(property: &str, value: &str) -> Option<String> {
    let value = value.trim();
    // Nothing that could end the text it is put in.
    let safe = |c: char| !c.is_control() || c.is_whitespace();
    if value.is_empty() || value.len() > 200 || value.contains(['"', '\'', '`', '<', '>', '{', '}', '\\', ';'])
        || !value.chars().all(safe)
    {
        return None;
    }
    let rule = rule(property)?;
    let made = |name: &str| Some(join(rule.prefix, name));
    let pixels = in_pixels(value);
    let sizes = if matches!(property, "width" | "height") { SIZES } else if is_size(property) { LIMITS } else { "" };
    let known = pairs(rule.words).chain(pairs(sizes)).find(|(known, _)| *known == value || *known == pixels);
    if let Some((_, name)) = known {
        return made(name);
    }
    if is_spacing(property) {
        if let Some((_, name)) = pairs(SPACING).find(|(known, _)| *known == pixels) {
            return made(name);
        }
        let steps = pixels.strip_suffix("px").and_then(|number| number.parse::<f64>().ok()).map(|pixels| pixels / 4.0);
        if let Some(steps) = steps.filter(|steps| STEPS.contains(steps)) {
            return made(&steps.to_string());
        }
    }
    match property {
        "color" | "backgroundColor" | "borderColor" => {
            if let Some(name) = parse_color(value).and_then(named) {
                return made(&name);
            }
        }
        "opacity" => {
            let percent = value.parse::<f64>().ok().map(|part| (part * 100.0 * 1e6).round() / 1e6);
            if let Some(percent) = percent.filter(|percent| (0.0..=100.0).contains(percent) && percent % 5.0 == 0.0) {
                return made(&percent.to_string());
            }
        }
        "gridTemplateColumns" | "gridTemplateRows" => {
            static EVEN: LazyLock<Regex> =
                LazyLock::new(|| Regex::new(r"^repeat\((\d+),\s*minmax\(0(?:px)?,\s*1fr\)\)$").unwrap());
            if let Some(found) = EVEN.captures(value) {
                return made(&found[1]);
            }
        }
        "gridColumn" | "gridRow" => {
            static SPAN: LazyLock<Regex> =
                LazyLock::new(|| Regex::new(r"^span\s+(\d+)(?:\s*/\s*span\s+(\d+))?$").unwrap());
            if value == "1 / -1" {
                return made("span-full");
            }
            if let Some(found) = SPAN.captures(value) {
                return made(&format!("span-{}", &found[1]));
            }
        }
        _ => {}
    }
    rule.open.then(|| join(rule.prefix, &format!("[{}]", value.split_whitespace().collect::<Vec<_>>().join("_"))))
}

/// Whether a class is for this property, also if only from some width of the screen on.
pub fn is_for(class: &str, property: &str) -> bool {
    let Some(rule) = rule(property) else { return false };
    let class = match class.split_once(':') {
        Some(("sm" | "md" | "lg" | "xl" | "2xl", class)) => class,
        _ => class,
    };
    let class = class.strip_prefix('-').unwrap_or(class);
    let name = match class.strip_prefix(rule.prefix) {
        Some(name) => name,
        None if class == rule.prefix.trim_end_matches('-') => "",
        None => return false,
    };
    let word = |words: &str| pairs(words).any(|(_, known)| known == name);
    if is_color(property) {
        return is_color_name(property, name);
    }
    if rule.whole {
        // Such as `gap-x-2` for `gap-`.
        return !["x-", "y-", "items-", "self-"].iter().any(|other| name.starts_with(other));
    }
    if name.starts_with('[') {
        return rule.open && !looks_like_color(name);
    }
    let number = !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_digit());
    word(rule.words) || word(rule.also) || (rule.open && number)
}

/// Colors can have any name, so this is all that is not something else.
fn is_color_name(property: &str, name: &str) -> bool {
    if name.starts_with('[') {
        return looks_like_color(name);
    }
    let first = name.split('-').next().unwrap_or(name);
    let others = match property {
        "color" => "wrap nowrap balance pretty ellipsis clip opacity shadow",
        "backgroundColor" => {
            "auto cover contain center top bottom left right fixed local scroll repeat no clip origin gradient linear \
             radial conic blend none opacity position size"
        }
        _ => "t b l r x y s e collapse separate spacing opacity",
    };
    let taken = match property {
        "color" => is_for(&format!("text-{name}"), "fontSize") || is_for(&format!("text-{name}"), "textAlign"),
        "borderColor" => is_for(&format!("border-{name}"), "borderWidth") || is_for(&format!("border-{name}"), "borderStyle"),
        _ => false,
    };
    !name.is_empty() && !taken && !others.split_whitespace().any(|other| other == first)
}

fn looks_like_color(name: &str) -> bool {
    let name = name.trim_start_matches('[');
    let starts = ["#", "rgb", "hsl", "hwb", "lab", "lch", "oklab", "oklch", "color", "var(", "--"];
    starts.iter().any(|start| name.starts_with(start))
}

/// Red, green and blue, if one cannot see through it.
fn parse_color(value: &str) -> Option<[i32; 3]> {
    let value = value.to_lowercase();
    match value.as_str() {
        "white" => return Some([255; 3]),
        "black" => return Some([0; 3]),
        _ => {}
    }
    if let Some(hex) = value.strip_prefix('#').filter(|hex| hex.bytes().all(|byte| byte.is_ascii_hexdigit())) {
        let long: String = match hex.len() {
            3 | 4 => hex.chars().flat_map(|digit| [digit, digit]).collect(),
            _ => hex.into(),
        };
        let part = |at: usize| long.get(at..at + 2).and_then(|part| i32::from_str_radix(part, 16).ok());
        let solid = long.len() == 6 || (long.len() == 8 && part(6) == Some(255));
        return if solid { Some([part(0)?, part(2)?, part(4)?]) } else { None };
    }
    let inner = value.strip_prefix("rgba(").or_else(|| value.strip_prefix("rgb("))?.strip_suffix(')')?;
    let mut parts = inner.split([',', ' ', '/']).filter(|part| !part.is_empty());
    let mut next = || parts.next()?.parse::<i32>().ok();
    let color = [next()?, next()?, next()?];
    parts.next().is_none_or(|alpha| matches!(alpha, "1" | "1.0" | "100%")).then_some(color)
}

/// What Tailwind calls a color.
fn named(color: [i32; 3]) -> Option<String> {
    match color {
        [255, 255, 255] => return Some("white".into()),
        [0, 0, 0] => return Some("black".into()),
        _ => {}
    }
    let all = PALETTE.iter().flat_map(|(name, shades)| shades.split(' ').zip(SHADES).map(move |found| (name, found)));
    let mut best = (NEAR * NEAR + 1, None);
    let _ = all.into_iter().try_for_each(|(name, (hex, shade))| {
        let number = i32::from_str_radix(hex, 16).unwrap_or_default();
        let parts = [number >> 16, (number >> 8) & 255, number & 255];
        let far = parts.iter().zip(color).map(|(a, b)| (a - b).pow(2)).sum();
        if far < best.0 {
            best = (far, Some(format!("{name}-{shade}")));
        }
        if far == 0 { ControlFlow::Break(()) } else { ControlFlow::Continue(()) }
    });
    best.1
}

/// The classes with this one in place of those for the same property.
pub fn put(classes: &str, property: &str, class: &str) -> String {
    let kept = classes.split_whitespace().filter(|old| !is_for(old, property));
    kept.chain([class]).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_become_classes() {
        for (property, value, wanted) in [
            ("fontSize", "1rem", "text-base"),
            ("fontSize", "17px", "text-[17px]"),
            ("color", "rgb(239, 68, 68)", "text-red-500"),
            ("color", "rgba(0, 0, 0, 0.5)", "text-[rgba(0,_0,_0,_0.5)]"),
            ("color", "#fff", "text-white"),
            ("backgroundColor", "#123456", "bg-[#123456]"),
            ("borderWidth", "1px", "border"),
            ("borderTopLeftRadius", "4px", "rounded-tl"),
            ("paddingTop", "14px", "pt-3.5"),
            ("marginLeft", "-8px", "ml-[-8px]"),
            ("width", "50%", "w-1/2"),
            ("maxWidth", "28rem", "max-w-md"),
            ("opacity", "0.55", "opacity-55"),
            ("gridTemplateColumns", "repeat(3, minmax(0, 1fr))", "grid-cols-3"),
            ("gridColumn", "span 2 / span 2", "col-span-2"),
            ("flexGrow", "1", "grow"),
        ] {
            assert_eq!(class(property, value).as_deref(), Some(wanted), "{property}: {value}");
        }
        for (property, value) in [("display", "ruby"), ("color", "red\"> <b"), ("width", " "), ("zoom", "2")] {
            assert_eq!(class(property, value), None, "{property}: {value}");
        }
    }

    #[test]
    fn a_class_replaces_only_those_for_the_same_property() {
        let all = "text-center text-sm text-muted-foreground font-mono font-bold border border-t-2 border-input bg-cover \
            bg-primary/90 gap-2 gap-x-4 md:text-lg hover:text-xl -mt-2 rounded-lg rounded-tl-sm flex flex-col shadow-red-500";
        for (property, gone) in [
            ("fontSize", "text-sm md:text-lg"),
            ("color", "text-muted-foreground"),
            ("textAlign", "text-center"),
            ("fontWeight", "font-bold"),
            ("borderWidth", "border"),
            ("borderColor", "border-input"),
            ("backgroundColor", "bg-primary/90"),
            ("gap", "gap-2"),
            ("marginTop", "-mt-2"),
            ("borderRadius", "rounded-lg"),
            ("display", "flex"),
            ("flexDirection", "flex-col"),
            ("boxShadow", ""),
        ] {
            let found: Vec<_> = all.split_whitespace().filter(|class| is_for(class, property)).collect();
            assert_eq!(found.join(" "), gone, "{property}");
        }
        assert_eq!(put(" a  p-2 ", "padding", "p-4"), "a p-4");
    }
}
