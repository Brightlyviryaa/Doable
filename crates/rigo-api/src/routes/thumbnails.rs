//! Pictures of projects. Anyone with the address may see one, as an `<img>`
//! sends no token.

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
};

use crate::{
    Shared,
    http::{Answer, fail},
    zod,
};

pub async fn read(State(app): State<Shared>, Path(name): Path<String>, headers: HeaderMap) -> Answer {
    let Some(id) = name.strip_suffix(".png") else { return fail(400, "Only .png thumbnails are supported") };
    let all = (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*");
    let file = app.thumbnails.join(&name);
    let changed = match tokio::fs::metadata(&file).await {
        Ok(about) if zod::is_uuid(id) => about.modified().ok(),
        _ => None,
    };
    let since = changed.and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok());
    let picture = tokio::fs::read(&file);
    let (Some(since), Some(changed)) = (since, changed) else {
        // It may be made a moment later.
        let headers = [all, (header::CACHE_CONTROL, "no-store"), (header::CONTENT_TYPE, "text/plain;charset=UTF-8")];
        return Ok((StatusCode::NOT_FOUND, headers, "Not found").into_response());
    };
    let tag = format!("\"thumb-{:x}\"", since.as_millis());
    if headers.get(header::IF_NONE_MATCH).is_some_and(|known| known.as_bytes() == tag.as_bytes()) {
        return Ok((StatusCode::NOT_MODIFIED, [all]).into_response());
    }
    let modified = chrono::DateTime::<chrono::Utc>::from(changed).format("%a, %d %b %Y %H:%M:%S GMT").to_string();
    let fixed = [all, (header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, "public, max-age=30")];
    let about = [(header::ETAG, tag), (header::LAST_MODIFIED, modified)];
    Ok((fixed, about, picture.await?).into_response())
}
