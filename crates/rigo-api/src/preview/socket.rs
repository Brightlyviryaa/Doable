//! The connection over which a server tells a page that its code changed.

use std::time::Duration;

use axum::{
    body::Body,
    extract::Request,
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use hyper_util::rt::TokioIo;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy, split},
    time::timeout,
};
use uuid::Uuid;

use super::Previews;
use crate::gateway::remove_hop;

/// Proxies on the way end connections on which nothing is said for a while.
const SILENCE: Duration = Duration::from_secs(25);
/// A ping without content, as servers send it.
const PING: [u8; 2] = [0x89, 0];

pub fn is_wanted(headers: &HeaderMap) -> bool {
    headers.get(header::UPGRADE).is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"websocket"))
}

fn keep(headers: &mut HeaderMap) {
    headers.insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
    headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
}

pub async fn pass(previews: &Previews, project: Uuid, mut request: Request) -> Response {
    let Some(place) = previews.find(project) else { return StatusCode::BAD_GATEWAY.into_response() };
    // Vite listens at the root, whatever its settings tell the browser.
    let own = format!("/preview/{project}/__hmr");
    let path = request.uri().path();
    let is_own = path.get(..own.len()).is_some_and(|start| start.eq_ignore_ascii_case(&own)) && matches!(path.as_bytes().get(own.len()), None | Some(b'/'));
    let path = if is_own { "/".into() } else { request.uri().path_and_query().map_or("/".into(), ToString::to_string) };
    let Ok(uri) = format!("{}{path}", place.url).parse::<Uri>() else { return StatusCode::BAD_REQUEST.into_response() };
    *request.uri_mut() = uri;
    let browser = hyper::upgrade::on(&mut request);
    remove_hop(request.headers_mut());
    keep(request.headers_mut());
    // Vite says nothing at all to addresses that it does not know.
    let mut response = match timeout(SILENCE, previews.client.request(request)).await {
        Ok(Ok(response)) => response,
        failed => {
            tracing::debug!("the server of project {project} took no connection: {failed:?}");
            return StatusCode::BAD_GATEWAY.into_response();
        }
    };
    let server = hyper::upgrade::on(&mut response);
    let switched = response.status() == StatusCode::SWITCHING_PROTOCOLS;
    remove_hop(response.headers_mut());
    if !switched {
        return response.map(Body::new);
    }
    keep(response.headers_mut());
    tokio::spawn(async move {
        let Ok((browser, server)) = tokio::try_join!(browser, server) else { return };
        let (mut from_browser, mut to_browser) = split(TokioIo::new(browser));
        let (mut from_server, mut to_server) = split(TokioIo::new(server));
        let back = async {
            let mut part = vec![0; 16 * 1024];
            loop {
                let count = match timeout(SILENCE, from_server.read(&mut part)).await {
                    Ok(Ok(0) | Err(_)) => return,
                    Ok(Ok(count)) => count,
                    Err(_) => {
                        part[..2].copy_from_slice(&PING);
                        2
                    }
                };
                if to_browser.write_all(&part[..count]).await.is_err() || to_browser.flush().await.is_err() {
                    return;
                }
            }
        };
        tokio::select! {
            () = back => {}
            _ = copy(&mut from_browser, &mut to_server) => {}
        }
        // Both are closed here.
    });
    response.map(Body::new)
}
