//! How much the first page of a project loads, and how to make that less.

use std::{sync::LazyLock, time::Instant};

use axum::extract::{Path, State};
use futures_util::{StreamExt, stream};
use regex::Regex;
use reqwest::{Client, redirect::Policy};
use serde_json::{Value, json};
use url::Url;

use super::{check_project, projects::find};
use crate::{
    Shared,
    http::{Answer, User, data, fail},
    limits::{MAX_ASSET, MAX_ASSETS, SPEED_AT_ONCE, SPEED_TIMEOUT},
};

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Script,
    Style,
    Page,
    Image,
    Font,
    Other,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Script => "js",
            Self::Style => "css",
            Self::Page => "html",
            Self::Image => "image",
            Self::Font => "font",
            Self::Other => "other",
        }
    }

    fn of(address: &str, tag: &str, rel: &str) -> Self {
        let path = address.split('?').next().unwrap_or_default().to_lowercase();
        let ending = path.rsplit_once('.').map_or("", |(_, ending)| ending);
        match (tag, ending) {
            ("script", _) | (_, "js" | "mjs") => Self::Script,
            ("link", _) if rel == "stylesheet" => Self::Style,
            (_, "css") => Self::Style,
            (_, "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg" | "avif" | "ico") => Self::Image,
            (_, "woff" | "woff2" | "ttf" | "otf" | "eot") => Self::Font,
            ("img", _) => Self::Image,
            _ => Self::Other,
        }
    }
}

/// What a page asks for, from its own server only: it could name any other.
fn assets(page: &str, root: &Url) -> Vec<(Url, Kind)> {
    static TAGS: LazyLock<[(&str, Regex); 3]> = LazyLock::new(|| {
        [
            ("script", r#"(?i)<script[^>]+src=["']([^"']+)["']"#),
            ("link", r"(?i)<link([^>]*)>"),
            ("img", r#"(?i)<img[^>]+src=["']([^"']+)["']"#),
        ]
        .map(|(tag, pattern)| (tag, Regex::new(pattern).expect("a valid pattern")))
    });
    static HREF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)href=["']([^"']+)["']"#).expect("valid"));
    static REL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)rel=["']([^"']+)["']"#).expect("valid"));
    let mut found: Vec<(Url, Kind)> = Vec::new();
    for (tag, pattern) in &*TAGS {
        for one in pattern.captures_iter(page) {
            let mut address = &one[1];
            let mut rel = "";
            if *tag == "link" {
                rel = REL.captures(address).and_then(|rel| rel.get(1)).map_or("", |rel| rel.as_str());
                let Some(href) = HREF.captures(address).and_then(|href| href.get(1)) else { continue };
                address = href.as_str();
            }
            let Ok(url) = root.join(address) else { continue };
            if address.starts_with('#') || url.origin() != root.origin() || found.iter().any(|(known, _)| *known == url) {
                continue;
            }
            found.push((url, Kind::of(address, tag, rel)));
            if found.len() == MAX_ASSETS {
                return found;
            }
        }
    }
    found
}

/// The text of an answer if it is wanted, its size and how long it took to begin.
struct Loaded {
    text: Vec<u8>,
    size: usize,
    wait: u64,
    ok: bool,
}

async fn load(client: &Client, url: &Url, keep: bool) -> Loaded {
    let start = Instant::now();
    let mut loaded = Loaded { text: Vec::new(), size: 0, wait: 0, ok: false };
    let answer = client.get(url.clone()).send().await;
    loaded.wait = start.elapsed().as_millis() as u64;
    let Ok(mut answer) = answer else { return loaded };
    let ok = answer.status().is_success();
    while let Ok(part) = answer.chunk().await {
        let Some(part) = part else {
            loaded.ok = ok;
            break;
        };
        loaded.size += part.len();
        if loaded.size > MAX_ASSET {
            break;
        }
        if keep {
            loaded.text.extend_from_slice(&part);
        }
    }
    loaded
}

fn kilobytes(size: usize) -> u64 {
    (size as f64 / 1024.0).round() as u64
}

fn rating(value: u64, good: u64, poor: u64) -> &'static str {
    match value {
        value if value <= good => "good",
        value if value <= poor => "needs-improvement",
        _ => "poor",
    }
}

fn share(size: u64, part: f64) -> u64 {
    (size as f64 * part).round() as u64
}

fn report(wait: u64, page: usize, files: &[(String, Kind, usize)], requests: usize) -> Value {
    let sum = |kind: Kind| files.iter().filter(|file| file.1 == kind).map(|file| file.2).sum::<usize>();
    let html = page + sum(Kind::Page);
    let total = kilobytes(page + files.iter().map(|file| file.2).sum::<usize>());
    let [scripts, styles, images, fonts, other] =
        [Kind::Script, Kind::Style, Kind::Image, Kind::Font, Kind::Other].map(|kind| kilobytes(sum(kind)));

    // Points off for what is more than it should be, up to a most.
    let off = |value: u64, free: f64, range: f64, most: f64| ((value as f64 - free) / range * most).clamp(0.0, most);
    let score = 100.0
        - off(wait, 200.0, 800.0, 15.0)
        - off(total, 500.0, 1500.0, 30.0)
        - off(scripts, 200.0, 600.0, 25.0)
        - off(images, 200.0, 800.0, 20.0)
        - off(requests as u64 - 1, 20.0, 20.0, 10.0);

    let mut advice = Vec::new();
    let mut say = |id: &str, title: &str, description: String, impact: &str, savings: String, prompt: &str| {
        advice.push(json!({
            "id": id, "title": title, "description": description, "impact": impact, "savings": savings,
            "fixPrompt": prompt,
        }));
    };
    if scripts > 200 {
        say(
            "large-js",
            "Reduce JavaScript bundle size",
            format!("JavaScript totals {scripts} KB. Large bundles delay interactivity and increase parse time on slower devices."),
            if scripts > 500 { "high" } else { "medium" },
            format!("~{} KB potential", share(scripts, 0.4)),
            "Audit all JavaScript files. Use dynamic import() for routes or components not needed on the initial page \
             load. Remove any unused libraries and prefer lighter alternatives.",
        );
    }
    if images > 100 {
        say(
            "large-images",
            "Optimize images",
            format!("Images total {images} KB. Converting to WebP and serving at the correct resolution can significantly reduce transfer size."),
            if images > 300 { "high" } else { "medium" },
            format!("~{} KB potential", share(images, 0.5)),
            "Convert JPEG and PNG images to WebP. Add explicit width and height attributes to all <img> tags to \
             prevent layout shift. Compress images to quality 80.",
        );
    }
    if wait > 300 {
        say(
            "slow-ttfb",
            "Improve server response time",
            format!("The preview page took {wait} ms to start responding (TTFB). Fast pages typically respond in under 200 ms."),
            if wait > 800 { "high" } else { "low" },
            format!("{} ms TTFB", wait - 200),
            "Check if any server-side work happens before the first byte is sent. For static sites, ensure assets are \
             served from a fast host or CDN close to users.",
        );
    }
    if styles > 50 {
        say(
            "large-css",
            "Reduce stylesheet size",
            format!("CSS totals {styles} KB. Many apps include unused CSS rules. Removing them reduces render-blocking stylesheet download time."),
            "medium",
            format!("~{} KB potential", share(styles, 0.4)),
            "Use Tailwind CSS purge / PurgeCSS to remove unused rules. Audit style sheets for dead selectors. Only \
             import the CSS you actually use.",
        );
    }
    if requests > 20 {
        say(
            "many-requests",
            "Reduce number of requests",
            format!("The page makes {requests} requests. Each extra round-trip adds latency, especially on mobile connections."),
            "low",
            format!("{} fewer requests", requests - 10),
            "Bundle small scripts and stylesheets together. Use sprite sheets or inline small SVG icons. Lazy-load \
             assets that are not needed immediately.",
        );
    }
    if advice.is_empty() {
        let description = format!(
            "Total transfer is {total} KB across {requests} requests with a {wait} ms TTFB — within reasonable bounds for a preview app."
        );
        advice.push(json!({
            "id": "looks-good", "title": "Transfer size looks good", "description": description, "impact": "low",
            "savings": "—",
            "fixPrompt": "Continue monitoring as the app grows. Consider adding image lazy-loading and code splitting for larger features.",
        }));
    }

    let mut sorted: Vec<_> = files.iter().filter(|file| file.2 > 0).collect();
    sorted.sort_by_key(|file| std::cmp::Reverse(file.2));
    let mut listed = vec![json!({ "name": "index.html", "size": kilobytes(page), "type": "html" })];
    let shown = |(name, kind, size): &(String, Kind, usize)| json!({ "name": name, "size": kilobytes(*size), "type": kind.name() });
    listed.extend(sorted.into_iter().map(shown));
    let metric = |name: &str, value: u64, most: u64, good: u64, poor: u64| {
        json!({ "name": name, "value": value, "unit": "KB", "maxValue": most, "rating": rating(value, good, poor) })
    };
    json!({
        "score": score.max(0.0).round() as u64,
        "webVitals": [
            { "name": "Time to First Byte", "shortName": "TTFB", "value": wait, "unit": "ms", "target": "< 200ms",
              "rating": rating(wait, 299, 799) },
            { "name": "Total Transfer Size", "shortName": "Size", "value": total, "unit": "KB", "target": "< 500 KB",
              "rating": rating(total, 500, 1500) },
            { "name": "Request Count", "shortName": "Reqs", "value": requests, "unit": "", "target": "< 20",
              "rating": rating(requests as u64, 20, 40) },
        ],
        "additionalMetrics": [
            metric("JavaScript", scripts, 1000, 200, 500), metric("CSS", styles, 200, 50, 150),
            metric("Images", images, 1000, 200, 600), metric("Fonts", fonts, 200, 60, 150),
        ],
        "bundle": {
            "js": scripts, "css": styles, "html": kilobytes(html), "images": images, "fonts": fonts, "other": other,
            "total": total, "files": listed,
        },
        "recommendations": advice,
    })
}

/// The last part of an address, as people write it.
fn file_name(url: &Url) -> String {
    let name = url.path().rsplit('/').next().unwrap_or_default();
    // A name is all that is wanted from the pair.
    url::form_urlencoded::parse(name.replace('+', "%2B").replace('&', "%26").replace('=', "%3D").as_bytes())
        .next()
        .map_or_else(|| url.path().to_owned(), |(name, _)| name.into_owned())
}

pub async fn audit(State(app): State<Shared>, User(user): User, Path(id): Path<String>) -> Answer {
    find(&app, &id, user).await?;
    let project = check_project(&id)?;
    let Some(address) = app.previews.find(project).map(|place| place.url) else {
        return fail(409, "Preview not running. Open the preview first, then run the audit.");
    };
    let root = Url::parse(&address)?;
    // The app could send this program to any other server here.
    let origin = root.origin();
    let same = Policy::custom(move |attempt| {
        if attempt.url().origin() == origin && attempt.previous().len() < 5 { attempt.follow() } else { attempt.stop() }
    });
    let client = Client::builder().no_proxy().timeout(SPEED_TIMEOUT).redirect(same).build()?;
    let page = load(&client, &root, true).await;
    if !page.ok && page.size == 0 {
        return fail(409, "Preview did not respond. Make sure the preview is running.");
    }
    let assets = assets(&String::from_utf8_lossy(&page.text), &root);
    let requests = assets.len() + 1;
    let files: Vec<_> = stream::iter(assets)
        .map(async |(url, kind)| {
            let loaded = load(&client, &url, false).await;
            loaded.ok.then(|| (file_name(&url), kind, loaded.size))
        })
        .buffered(SPEED_AT_ONCE)
        .filter_map(async |file| file)
        .collect()
        .await;
    data(report(page.wait, page.size, &files, requests))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_is_on_the_same_server_is_loaded() {
        let page = r##"
            <script type="module" src="/src/main.tsx"></script><script src="http://127.0.0.1:3100@evil/x.js"></script>
            <link rel="stylesheet" href="/a?x"><link rel="icon" href="/i.svg"><link href="#x">
            <img alt="" src="b.PNG?v=1"><img src="data:image/png;base64,AA"><img src="//other.example/c.png">
            <script src="/src/main.tsx"></script>"##;
        let root = Url::parse("http://127.0.0.1:3100").unwrap();
        let found: Vec<_> = assets(page, &root).iter().map(|(url, kind)| (url.path().to_owned(), kind.name())).collect();
        let wanted = [("/src/main.tsx", "js"), ("/a", "css"), ("/i.svg", "image"), ("/b.PNG", "image")];
        assert_eq!(found, wanted.map(|(path, kind)| (path.to_owned(), kind)));
        assert_eq!(file_name(&Url::parse("http://x/a/b%20c+d=1.js?v").unwrap()), "b c+d=1.js");
    }

    #[test]
    fn pages_that_load_much_get_advice() {
        let files = [("a.js".to_owned(), Kind::Script, 800 * 1024), ("b.png".to_owned(), Kind::Image, 100)];
        let report = report(1000, 1024, &files, 3);
        // 15 for the wait, 6 for the size, 25 for the scripts.
        assert_eq!(report["score"], 54);
        assert_eq!(report["bundle"]["total"], 801);
        let ids: Vec<_> = report["recommendations"].as_array().unwrap().iter().map(|one| &one["id"]).collect();
        assert_eq!(ids, ["large-js", "slow-ttfb"]);
        assert_eq!(report["recommendations"][0]["savings"], "~320 KB potential");
    }
}
