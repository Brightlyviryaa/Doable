use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

use crate::{
    js,
    limits::{IMAGE_TIMEOUT, MAX_IMAGE},
    server::{App, Outcome},
    ui::{self, Card, Download, Preview, escape},
};

const LABEL: &str = "Imagen 4";
const MODEL: &str = "imagen-4.0-generate-001";
const KEY: &str = "GEMINI_API_KEY";
const SERVICE: &str = "https://generativelanguage.googleapis.com";

/// Makes pictures with Google Imagen. The host saves them in the project; see
/// services/api/src/mcp/generated-image-persist.ts.
pub struct Image {
    key: Option<String>,
    service: String,
}

impl Image {
    pub fn from_env() -> Self {
        let key = std::env::var(KEY).ok().filter(|key| !key.is_empty());
        Self { key, service: SERVICE.into() }
    }
}

impl App for Image {
    const NAME: &'static str = "image-generator";
    const TOOLS: &'static str = include_str!("../assets/image.tools.json");

    async fn call(&self, tool: &str, args: &Value) -> Option<Outcome> {
        match tool {
            "generate_image" => Some(self.generate(args).await),
            _ => None,
        }
    }
}

/// Six random letters and digits.
fn suffix() -> Result<String, String> {
    let mut bytes = [0; 6];
    getrandom::fill(&mut bytes).map_err(|error| error.to_string())?;
    let digits = b"0123456789abcdefghijklmnopqrstuvwxyz";
    Ok(bytes.iter().map(|byte| char::from(digits[usize::from(*byte) % 36])).collect())
}

impl Image {
    async fn generate(&self, args: &Value) -> Outcome {
        let prompt = js::string(&args["prompt"]).trim().to_owned();
        if prompt.is_empty() {
            return Err("Error: 'prompt' is required.".into());
        }
        let shape = args["aspect_ratio"].as_str().unwrap_or_default();
        let shape = if ["16:9", "9:16", "4:3", "3:4"].contains(&shape) { shape } else { "1:1" };
        let Some(key) = &self.key else {
            return Err(format!(
                "Image generation is not configured: {KEY} is not set. Add it to the API's \
                 .env and restart the API. Tell the user this — do not retry."
            ));
        };
        let data = self.request(&prompt, shape, key).await;
        let data = data.map_err(|error| format!("Image generation failed ({LABEL}): {error}"))?;
        let bytes = STANDARD.decode(&data);
        let bytes = bytes.map_err(|_| format!("Image generation failed ({LABEL}): bad image data"))?;
        let id = format!("img_{}_{}", ui::now(), suffix()?);
        let url = format!("/generated/{id}.png");
        let title = if prompt.encode_utf16().count() > 60 {
            format!("{}…", js::cut(&prompt, 57))
        } else {
            prompt.clone()
        };
        let preview = format!(
            "<div style=\"display:flex;justify-content:center;align-items:center;\">\
             <img src=\"data:image/png;base64,{data}\" alt=\"{}\" \
             style=\"max-width:100%;max-height:220px;border-radius:10px;display:block;\" /></div>",
            escape(&prompt)
        );
        let card = Card {
            icon: "🎨",
            title: &title,
            subtitle: format!("{LABEL} · {shape} · {} KB", js::fixed(bytes.len() as f64 / 1024.0, 0)),
            hint: &format!("Generated with {LABEL} · saved to your project at {url}"),
            preview: Preview::Inline(&preview),
            downloads: vec![Download {
                label: "📥 Download .png",
                name: format!("{id}.png"),
                mime: "image/png",
                data: &bytes,
            }],
        };
        let facts = json!({
            "status": "completed", "asset_id": id, "image_url": url,
            "model": MODEL, "prompt": prompt, "aspect_ratio": shape,
        });
        Ok(vec![
            ui::text(facts.to_string()),
            json!({ "type": "image", "data": data, "mimeType": "image/png" }),
            ui::resource(format!("ui://image-generator/result/{id}"), card.html()),
        ])
    }

    /// The picture in base64.
    async fn request(&self, prompt: &str, shape: &str, key: &str) -> Result<String, String> {
        // The address is left out: errors end up in the chat.
        let failed = |error: reqwest::Error| error.without_url().to_string();
        let client = reqwest::Client::builder().timeout(IMAGE_TIMEOUT).build().map_err(failed)?;
        let body = json!({
            "instances": [{ "prompt": prompt }],
            "parameters": { "sampleCount": 1, "aspectRatio": shape },
        });
        let request = client
            .post(format!("{}/v1beta/models/{MODEL}:predict", self.service))
            .header("x-goog-api-key", key)
            .json(&body);
        let mut answer = request.send().await.map_err(failed)?;
        let status = answer.status();
        let mut body = Vec::new();
        while let Some(chunk) = answer.chunk().await.map_err(failed)? {
            if body.len() + chunk.len() > MAX_IMAGE {
                return Err("the answer is too large".into());
            }
            body.extend_from_slice(&chunk);
        }
        if !status.is_success() {
            let text = String::from_utf8_lossy(&body);
            return Err(format!("Gemini error {}: {}", status.as_u16(), js::cut(&text, 300)));
        }
        let mut answer: Value = serde_json::from_slice(&body).map_err(|error| error.to_string())?;
        match answer["predictions"][0]["bytesBase64Encoded"].take() {
            Value::String(data) if !data.is_empty() => Ok(data),
            _ => Err("Gemini returned no image data.".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    /// Answers one request and returns what it was.
    async fn service(status: &str, body: String) -> (Image, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let service = format!("http://{}", listener.local_addr().unwrap());
        let head = format!("HTTP/1.1 {status}\r\ncontent-length: {}\r\n\r\n", body.len());
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"}}") {
                assert!(stream.read_buf(&mut request).await.unwrap() > 0);
            }
            stream.write_all((head + &body).as_bytes()).await.unwrap();
            String::from_utf8(request).unwrap()
        });
        (Image { key: Some("test-key".into()), service }, task)
    }

    #[tokio::test]
    async fn a_picture_comes_with_its_path() {
        let data = STANDARD.encode([7; 2048]);
        let body = json!({ "predictions": [{ "bytesBase64Encoded": data }] }).to_string();
        let (image, request) = service("200 OK", body).await;
        let args = json!({ "prompt": "a \"dog\"", "aspect_ratio": "16:9" });
        let content = image.generate(&args).await.unwrap();
        let request = request.await.unwrap();
        assert!(request.starts_with("POST /v1beta/models/imagen-4.0-generate-001:predict "));
        assert!(request.contains("x-goog-api-key: test-key"));
        assert!(request.ends_with(r#"{"instances":[{"prompt":"a \"dog\""}],"parameters":{"sampleCount":1,"aspectRatio":"16:9"}}"#));
        let facts: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
        let id = facts["asset_id"].as_str().unwrap();
        assert!(id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'), "{id}");
        assert_eq!(facts["image_url"], format!("/generated/{id}.png"));
        assert_eq!(content[1]["data"], *data);
        let card = content[2]["resource"]["text"].as_str().unwrap();
        assert!(card.contains("Imagen 4 · 16:9 · 2 KB") && card.contains("alt=\"a &quot;dog&quot;\""));
    }

    #[tokio::test]
    async fn errors_reach_the_ai() {
        let (image, _request) = service("429 Too Many", "no credit".into()).await;
        let error = image.generate(&json!({ "prompt": "dog" })).await.unwrap_err();
        assert_eq!(error, "Image generation failed (Imagen 4): Gemini error 429: no credit");
    }
}
