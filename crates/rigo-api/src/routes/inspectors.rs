//! The pages with which chats show the data of an app, in a frame.

use axum::{
    extract::Path,
    http::header::{CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE},
    response::{IntoResponse, Response},
};

const POLICY: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
                      img-src 'self' data:; connect-src 'self'";

macro_rules! page {
    ($kind:literal, $name:literal) => {
        (concat!($kind, "; charset=utf-8"), include_str!(concat!("inspectors/", $name)))
    };
}

pub async fn read(Path(name): Path<String>) -> Response {
    let (kind, text) = match name.as_str() {
        "schema-inspector.html" => page!("text/html", "schema-inspector.html"),
        "schema-inspector.js" => page!("application/javascript", "schema-inspector.js"),
        "table-inspector.html" => page!("text/html", "table-inspector.html"),
        "table-inspector.js" => page!("application/javascript", "table-inspector.js"),
        "shared/host-bridge.js" => page!("application/javascript", "shared/host-bridge.js"),
        "shared/styles.css" => page!("text/css", "shared/styles.css"),
        _ => return (axum::http::StatusCode::NOT_FOUND, "Not Found").into_response(),
    };
    ([(CONTENT_TYPE, kind), (CONTENT_SECURITY_POLICY, POLICY), (CACHE_CONTROL, "no-store")], text).into_response()
}
