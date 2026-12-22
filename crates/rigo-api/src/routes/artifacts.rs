//! Presentations, tables and other files that the AI made in a chat. Whoever
//! has the address of one may get it, as a link sends no token.

use std::{collections::HashMap, io, path::PathBuf, time::Duration};

use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::header,
    response::IntoResponse,
};
use tokio::{fs, time::interval};
use tokio_util::io::ReaderStream;

use crate::{
    Shared,
    http::{Answer, fail},
    limits::ARTIFACT_AGE,
    zod,
};

/// Its name for people: what comes after `<uuid>-`.
fn known(name: &str) -> Option<&str> {
    let (id, rest) = name.split_at_checked(36)?;
    let shown = rest.strip_prefix('-')?;
    let plain = shown.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'));
    (zod::is_uuid(id) && plain && !shown.is_empty() && !shown.starts_with('.')).then_some(shown)
}

pub async fn read(
    State(app): State<Shared>,
    Path(name): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Answer {
    let Some(shown) = known(&name) else { return fail(404, "Not found") };
    let Ok(file) = fs::File::open(app.artifacts.join(&name)).await else { return fail(404, "Not found") };
    let kind = match shown.rsplit('.').next().unwrap_or_default() {
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "csv" => "text/csv; charset=utf-8",
        "md" => "text/markdown; charset=utf-8",
        "html" => "text/html; charset=utf-8",
        "pdf" => "application/pdf",
        "png" => "image/png",
        _ => "application/octet-stream",
    };
    let inline = query.get("inline").is_some_and(|inline| inline == "1");
    let how = if inline { "inline" } else { "attachment" };
    let headers = [
        (header::CONTENT_TYPE, kind.to_owned()),
        (header::CONTENT_LENGTH, file.metadata().await?.len().to_string()),
        (header::CONTENT_DISPOSITION, format!("{how}; filename=\"{shown}\"")),
        (header::CACHE_CONTROL, "private, max-age=3600".to_owned()),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
    ];
    let mut response = (headers, Body::from_stream(ReaderStream::new(file))).into_response();
    if inline {
        // A page may run, but not as a page of this server.
        let domain = &app.sites.domain;
        let policy = format!(
            "sandbox allow-scripts allow-popups allow-downloads allow-modals; \
             frame-ancestors 'self' https://*.{domain} https://{domain} http://localhost:* http://127.0.0.1:*"
        );
        response.headers_mut().insert(header::CONTENT_SECURITY_POLICY, policy.parse()?);
    }
    Ok(response)
}

/// Removes them after a while, for as long as the program runs.
pub async fn forget_old(folder: PathBuf) {
    let mut hour = interval(Duration::from_secs(60 * 60));
    loop {
        hour.tick().await;
        match forget(&folder).await {
            Err(error) if error.kind() != io::ErrorKind::NotFound => tracing::warn!("cannot remove old files: {error}"),
            _ => {}
        }
    }
}

pub async fn forget(folder: &std::path::Path) -> io::Result<()> {
    let mut entries = fs::read_dir(folder).await?;
    while let Some(entry) = entries.next_entry().await? {
        let age = entry.metadata().await.and_then(|about| about.modified()).map(|time| time.elapsed().unwrap_or_default());
        if known(&entry.file_name().to_string_lossy()).is_some() && age.is_ok_and(|age| age > ARTIFACT_AGE) {
            fs::remove_file(entry.path()).await?;
        }
    }
    Ok(())
}
