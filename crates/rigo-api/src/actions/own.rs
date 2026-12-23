//! Actions that the packages of the services do not have, or do worse.

use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{Client, Method, RequestBuilder, StatusCode, multipart};
use serde_json::{Value, json};
use uuid::Uuid;

use super::Asked;
use crate::{
    App,
    integrations::ask,
    limits::{MAX_MADE, SPEECH_TIMEOUT},
    supabase,
};

/// What there is besides the actions of the packages, as they describe theirs.
pub fn more(service: &str) -> Vec<Value> {
    let field = |name: &str, about: &str, required: bool| {
        json!({ "type": "STRING", "displayName": name, "description": about, "required": required })
    };
    match service {
        "elevenlabs" => vec![
            json!({
                "name": "elevenlabs-text-to-speech", "displayName": "Text to Speech (Free Tier)",
                "description": "Convert text to speech using ElevenLabs free tier model (non-streaming, cost-effective). Returns an audio URL.",
                "props": {
                    "text": field("Text", "The text to convert to speech", true),
                    "voice": field("Voice ID", "Voice ID to use (e.g., EXAVITQu4vr4xnSDxMaL for Sarah)", true),
                },
            }),
            json!({
                "name": "elevenlabs-speech-to-text", "displayName": "Speech to Text",
                "description": "Transcribe audio to text using ElevenLabs Scribe. Returns the transcribed text string.",
                "props": {
                    "audioBase64": field("Audio (Base64)", "Base64-encoded audio data to transcribe", true),
                    "mimeType": field("MIME Type", "Audio MIME type (e.g., audio/webm, audio/wav, audio/mp4). Defaults to audio/webm.", false),
                    "languageCode": field("Language Code", "BCP-47 language code (e.g., 'en'). Leave empty for auto-detect.", false),
                },
            }),
        ],
        "supabase" => vec![json!({
            "name": "execute_sql", "displayName": "Execute SQL",
            "description": "Execute raw SQL against the Supabase database (CREATE TABLE, ALTER, INSERT, SELECT, etc.). \
                Uses the account at Supabase when it is connected, and otherwise a function named exec_sql in the project.",
            "props": { "sql": field("SQL Query", "The SQL statement to execute", true) },
        })],
        _ => Vec::new(),
    }
}

/// Nothing if the package has to do it.
pub async fn run(app: &App, asked: &Asked<'_>, action: &str, access: &Value) -> Option<Result<Value, String>> {
    let done = match (asked.service, action) {
        ("elevenlabs", "elevenlabs-text-to-speech") => speak(app, asked, access).await,
        ("elevenlabs", "elevenlabs-speech-to-text") => listen(app, asked, access).await,
        ("supabase", "execute_sql") => sql(app, asked, access).await,
        _ => return None,
    };
    Some(done)
}

fn given<'a>(asked: &'a Asked<'_>, name: &str) -> Result<&'a str, String> {
    let text = asked.props[name].as_str().filter(|text| !text.trim().is_empty());
    text.ok_or_else(|| format!("{name} parameter is required"))
}

fn elevenlabs(app: &App, access: &Value, path: &str) -> Result<RequestBuilder, String> {
    let key = access["apiKey"].as_str().filter(|key| !key.is_empty()).ok_or("ElevenLabs API key is required")?;
    let region = match access["region"].as_str() {
        Some("us") => "api.us",
        Some("eu") => "api.eu",
        _ => "api",
    };
    let url = app.integrations.address(&format!("https://{region}.elevenlabs.io/v1/{path}"));
    let client: &Client = &app.integrations.client;
    Ok(client.post(url).header("xi-api-key", key).timeout(SPEECH_TIMEOUT))
}

fn wrong(status: StatusCode, said: &str) -> String {
    let said: String = said.chars().take(500).collect();
    format!("ElevenLabs answered {}: {said}", status.as_u16())
}

async fn speak(app: &App, asked: &Asked<'_>, access: &Value) -> Result<Value, String> {
    let (text, voice) = (given(asked, "text")?, given(asked, "voice")?);
    if !voice.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err("voice must be the ID of a voice".into());
    }
    // Of the models, this one is free.
    let body = json!({ "text": text, "model_id": "eleven_turbo_v2_5" });
    let request = elevenlabs(app, access, &format!("text-to-speech/{voice}?output_format=mp3_44100_128"))?.json(&body);
    let mut answer = request.send().await.map_err(|error| error.without_url().to_string())?;
    let mut sound = Vec::new();
    while let Some(part) = answer.chunk().await.map_err(|error| error.without_url().to_string())? {
        if sound.len() + part.len() > MAX_MADE {
            return Err("The sound is too large".into());
        }
        sound.extend_from_slice(&part);
    }
    if !answer.status().is_success() {
        return Err(wrong(answer.status(), &String::from_utf8_lossy(&sound)));
    }
    keep(app, "sound.mp3", &sound).await.map(Value::from)
}

/// Without what is not speech, which is in brackets, such as `[music]`.
fn spoken(text: &str) -> String {
    let mut words = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('[') {
        let Some((_, after)) = after.split_once(']') else { break };
        words.push_str(before);
        rest = after;
    }
    words.push_str(rest);
    words.trim().to_owned()
}

async fn listen(app: &App, asked: &Asked<'_>, access: &Value) -> Result<Value, String> {
    let sound = STANDARD.decode(given(asked, "audioBase64")?.trim()).map_err(|_| "audioBase64 is not base64")?;
    let kind = asked.props["mimeType"].as_str().and_then(|kind| kind.split(';').next()).unwrap_or("audio/webm").trim();
    let end = ["wav", "ogg", "mp4"].into_iter().find(|end| kind.contains(end)).unwrap_or("webm");
    let sound = multipart::Part::bytes(sound).file_name(format!("recording.{end}")).mime_str(kind);
    let mut form = multipart::Form::new()
        .part("file", sound.map_err(|_| "mimeType is not a type of sound")?)
        .text("model_id", "scribe_v1")
        // Or silence comes back as `[silence]`.
        .text("tag_audio_events", "false")
        .text("diarize", "false");
    if let Some(language) = asked.props["languageCode"].as_str().filter(|language| !language.is_empty()) {
        form = form.text("language_code", language.to_owned());
    }
    let (status, said) = ask(elevenlabs(app, access, "speech-to-text")?.multipart(form)).await?;
    if !status.is_success() {
        return Err(wrong(status, &said["detail"].to_string()));
    }
    let text = spoken(said["text"].as_str().or(said["transcript"].as_str()).unwrap_or_default());
    if !text.is_empty() {
        return Ok(text.into());
    }
    // Sometimes only the words are there.
    let words = said["words"].as_array().into_iter().flatten();
    let words = words.filter(|word| matches!(word["type"].as_str(), None | Some("word" | "spacing")));
    Ok(spoken(&words.filter_map(|word| word["text"].as_str()).collect::<String>()).into())
}

async fn sql(app: &App, asked: &Asked<'_>, access: &Value) -> Result<Value, String> {
    let query = given(asked, "sql")?;
    let url = access["url"].as_str().unwrap_or_default().trim_end_matches('/');
    let project = url.strip_prefix("https://").and_then(|host| host.strip_suffix(".supabase.co"));
    if let (Some(project), Some(user)) = (project, asked.user)
        && let Some(token) = supabase::token(app, user, asked.workspace).await.map_err(|error| error.reason())?
    {
        return supabase::query(app, &token, project, query).await.map_err(|refused| refused.reason);
    }
    let Some(key) = access["apiKey"].as_str().filter(|key| !key.is_empty() && !url.is_empty()) else {
        return Err("Supabase credentials missing. Please connect your Supabase account first.".into());
    };
    // Someone wrote this address.
    let request = app.mcp.request(Method::POST, &app.integrations.address(&format!("{url}/rest/v1/rpc/exec_sql")));
    let request = request.map_err(|error| error.reason)?.header("apikey", key).bearer_auth(key);
    let (status, body) = ask(request.header("prefer", "return=representation").json(&json!({ "query": query }))).await?;
    if status.is_success() {
        return Ok(body);
    }
    Err(format!(
        "To run SQL, sign in with Supabase in the settings of the integration, or create a Postgres function named \
         `exec_sql(query text)` in the project. It answered {}: {}",
        status.as_u16(),
        body["message"].as_str().unwrap_or_default()
    ))
}

/// Saves a file that a service made, and gives its address.
pub async fn keep(app: &App, name: &str, content: &[u8]) -> Result<String, String> {
    let end = name.rsplit_once('.').map(|(_, end)| end);
    let end = end.filter(|end| (1..=10).contains(&end.len()) && end.bytes().all(|byte| byte.is_ascii_alphanumeric()));
    let name = format!("{}.{}", Uuid::new_v4(), end.unwrap_or("bin"));
    let write = async {
        tokio::fs::create_dir_all(&app.made).await?;
        tokio::fs::write(app.made.join(&name), content).await
    };
    write.await.map_err(|error| format!("cannot save the file: {error}"))?;
    Ok(format!("{}/files/integration/{name}", app.actions.address))
}

#[cfg(test)]
mod tests {
    use super::spoken;

    #[test]
    fn only_speech_is_text() {
        assert_eq!(spoken(" [music] hello [laughter]there [x"), "hello there [x");
        assert_eq!(spoken("[silence]"), "");
    }
}
