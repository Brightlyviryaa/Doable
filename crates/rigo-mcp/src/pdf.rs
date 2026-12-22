use std::sync::Arc;

use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use serde_json::Value;
use tokio::{
    sync::Mutex,
    task::AbortHandle,
    time::{sleep, timeout},
};

use crate::{
    chrome::{Chrome, Page},
    js,
    limits::{CHROME_IDLE, RENDER_TIMEOUT},
    markdown::words,
    server::{App, Outcome, build_card, headline},
    ui::{self, Card, Download, Preview, fill},
};

/// Prints one document at a time. Chrome is kept for the next until it has
/// been idle for a while.
#[derive(Default)]
pub struct Pdf {
    chrome: Arc<Mutex<Option<Chrome>>>,
    idle: parking_lot::Mutex<Option<AbortHandle>>,
}

impl App for Pdf {
    const NAME: &'static str = "pdf-builder";
    const TOOLS: &'static str = include_str!("../assets/pdf.tools.json");

    async fn call(&self, tool: &str, args: &Value) -> Option<Outcome> {
        match tool {
            "create_pdf" => Some(create(args)),
            "build_pdf" => Some(self.build(args).await),
            _ => None,
        }
    }
}

/// Width and height in inches.
fn page_size(name: &Value) -> (&'static str, f64, f64) {
    match name.as_str() {
        Some("Letter") => ("Letter", 8.5, 11.0),
        Some("Legal") => ("Legal", 8.5, 14.0),
        Some("A3") => ("A3", 11.6929, 16.5354),
        Some("A5") => ("A5", 5.8268, 8.2677),
        _ => ("A4", 8.2677, 11.6929),
    }
}

/// A length such as `18mm` in inches. A bare number is in pixels.
fn inches(length: &Value, default: &str) -> Result<f64, String> {
    let length = if js::truthy(length) { js::string(length) } else { default.into() };
    let units = [("px", 1.0), ("in", 96.0), ("cm", 37.8), ("mm", 3.78), ("", 1.0)];
    let lower = length.trim().to_lowercase();
    units
        .iter()
        .find_map(|(unit, pixels)| Some((lower.strip_suffix(unit)?, pixels)))
        .and_then(|(number, pixels)| Some(js::number(number)? * pixels / 96.0))
        .filter(|inches| *inches >= 0.0)
        .ok_or_else(|| format!("Failed to parse parameter value: {length}"))
}

fn create(args: &Value) -> Outcome {
    let topic = js::string(&args["topic"]).trim().to_owned();
    if topic.is_empty() {
        return Err("Error: 'topic' is required.".into());
    }
    let or = |value: &Value, default: &str| {
        if js::truthy(value) { value.clone() } else { default.into() }
    };
    let (length, page) = (or(&args["length"], "medium"), or(&args["pageSize"], "A4"));
    let options = [
        ("topic", &Value::from(&*topic)),
        ("audience", &args["audience"]),
        ("tone", &args["tone"]),
        ("length", &length),
        ("pageSize", &page),
    ];
    let prompt = headline("BUILD_PDF", &options)
        + "\n"
        + &fill(
            include_str!("../assets/pdf.prompt.md"),
            &[
                ("topic", &topic.replace('"', "\\\"")),
                ("words", words(&length)),
                ("page", &js::string(&page)),
            ],
        );
    let card = ui::building(
        "Designing your PDF…",
        "Warming up — picking layout and typography.",
        &format!("📄 Designing a PDF document about \"{topic}\"…"),
        &prompt,
    );
    build_card(
        Pdf::NAME,
        card,
        "Build card shown. It will inject a BUILD_PDF prompt back as a new user turn. \
         Reply with ONE short sentence like \"Designing your PDF…\" and STOP. \
         DO NOT call write_file, create_file, edit_file, str_replace, or any \
         other tool — the next user turn will arrive automatically. \
         Wait for the BUILD_PDF prompt, then narrate progress and call build_pdf once.",
    )
}

impl Pdf {
    async fn print(&self, html: &str, page: &Page) -> Result<Vec<u8>, String> {
        let mut slot = self.chrome.lock().await;
        // Taken out, so that a failed or cancelled one is not used again.
        let mut chrome = match slot.take() {
            Some(chrome) => chrome,
            None => Chrome::start().await?,
        };
        let printed = timeout(RENDER_TIMEOUT, chrome.print(html, page)).await;
        let printed = printed.unwrap_or_else(|_| {
            Err(format!("PDF render timed out after {}ms", RENDER_TIMEOUT.as_millis()))
        });
        match printed {
            Ok(pdf) => {
                *slot = Some(chrome);
                drop(slot);
                self.stop_later();
                STANDARD.decode(pdf).map_err(|error| error.to_string())
            }
            Err(error) => {
                chrome.stop().await;
                Err(error)
            }
        }
    }

    fn stop_later(&self) {
        let chrome = self.chrome.clone();
        let task = tokio::spawn(async move {
            sleep(CHROME_IDLE).await;
            if let Some(chrome) = chrome.lock().await.take() {
                chrome.stop().await;
            }
        });
        if let Some(earlier) = self.idle.lock().replace(task.abort_handle()) {
            earlier.abort();
        }
    }

    pub async fn stop(&self) {
        if let Some(chrome) = self.chrome.lock().await.take() {
            chrome.stop().await;
        }
    }

    async fn build(&self, args: &Value) -> Outcome {
        let topic = js::string(&args["topic"]).trim().to_owned();
        let topic = if topic.is_empty() { "document".into() } else { topic };
        let html = js::string(&args["html"]);
        if html.trim().is_empty() {
            return Err("Error: `html` is required (the complete print-ready HTML document).".into());
        }
        let lower = html.to_ascii_lowercase();
        let has_root = lower.split("<html").skip(1).any(|rest| rest.starts_with(|c: char| c == '>' || c.is_whitespace()));
        if !has_root && !lower.contains("<!doctype") {
            return Err("Error: `html` does not look like a complete HTML document. Include `<!doctype html>` and `<html>`.".into());
        }
        let base = match &args["fileName"] {
            Value::Null => ui::slug(&topic),
            name => js::string(name),
        };
        let (size, width, height) = page_size(&args["pageSize"]);
        let landscape = js::truthy(&args["landscape"]);
        let margins = &args["margins"];
        let failed = |error| format!("PDF render failed: {error}");
        let page = Page {
            width,
            height,
            landscape,
            margins: [
                inches(&margins["top"], "18mm").map_err(failed)?,
                inches(&margins["right"], "16mm").map_err(failed)?,
                inches(&margins["bottom"], "18mm").map_err(failed)?,
                inches(&margins["left"], "16mm").map_err(failed)?,
            ],
        };
        let pdf = self.print(&html, &page).await.map_err(failed)?;
        let tags = Regex::new("<[^>]+>").map_err(|error| error.to_string())?;
        let words = tags.replace_all(&html, " ").split_whitespace().count();
        let turned = if landscape { " landscape" } else { "" };
        let kilobytes = js::fixed(pdf.len() as f64 / 1024.0, 1);
        let card = Card {
            icon: "📄",
            title: &format!("{base}.pdf"),
            subtitle: format!("{size}{turned} · ~{words} words · \"{topic}\""),
            hint: "HTML preview · download .pdf (rendered) or .html (source)",
            preview: Preview::Page(&html),
            downloads: vec![
                Download {
                    label: "📥 Download .pdf",
                    name: format!("{base}.pdf"),
                    mime: "application/pdf",
                    data: &pdf,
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
            ui::resource(format!("ui://pdf-builder/build/{}", ui::now()), card.html()),
            ui::text(format!(
                "PDF ready: {base}.pdf ({size}{turned}, {kilobytes} KB). User can preview, download .pdf, or download .html. Acknowledge briefly and stop."
            )),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn lengths() {
        for (length, expected) in [("1in", 1.0), ("96px", 1.0), ("48", 0.5), ("96mm", 3.78), ("0", 0.0)] {
            assert_eq!(inches(&json!(length), "1in"), Ok(expected), "{length}");
        }
        assert_eq!(inches(&json!(96), "2in"), Ok(1.0));
        assert_eq!(inches(&Value::Null, "2in"), Ok(2.0));
        for length in ["10pt", "wide", "-1in"] {
            assert!(inches(&json!(length), "1in").is_err(), "{length}");
        }
    }
}
