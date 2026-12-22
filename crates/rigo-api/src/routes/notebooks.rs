//! The server of NotebookLM, which runs beside this one. A browser extension
//! brings it cookies through here. It checks itself who that is.

use std::{collections::HashMap, sync::Arc, time::Duration};

use axum::{
    body::Body,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
};
use reqwest::{Client, Response};
use serde_json::json;
use tokio::{sync::Semaphore, time::timeout};

use crate::{
    Shared,
    http::{Answer, Json, answer},
    limits::{CONNECT_TIMEOUT, MAX_LISTENERS, MAX_PICTURE, SERVICE_TIMEOUT},
};

pub struct Notebooks {
    client: Client,
    server: String,
    listeners: Arc<Semaphore>,
}

async fn read(mut answer: Response) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    while let Some(part) = answer.chunk().await.map_err(|error| error.to_string())? {
        if bytes.len() + part.len() > MAX_PICTURE {
            return Err("the answer is too large".into());
        }
        bytes.extend_from_slice(&part);
    }
    Ok(bytes)
}

impl Notebooks {
    pub fn new(server: &str) -> Result<Self, reqwest::Error> {
        let client = Client::builder().no_proxy().connect_timeout(CONNECT_TIMEOUT).build()?;
        let listeners = Arc::new(Semaphore::new(MAX_LISTENERS));
        Ok(Self { client, server: server.trim_end_matches('/').to_owned(), listeners })
    }

    /// What it drew, which it keeps for some minutes.
    pub async fn picture(&self, job: &str) -> Result<Vec<u8>, String> {
        let request = self.client.get(format!("{}/infographic-image/{job}", self.server)).timeout(SERVICE_TIMEOUT);
        let answer = request.send().await.and_then(Response::error_for_status).map_err(|error| error.to_string())?;
        read(answer).await.and_then(|bytes| if bytes.is_empty() { Err("the picture is empty".into()) } else { Ok(bytes) })
    }
}

pub async fn sync(State(app): State<Shared>, headers: HeaderMap, body: Json) -> Answer {
    let body = body.value().unwrap_or_else(|_| json!({}));
    let agent = headers.get(header::USER_AGENT).cloned();
    let url = format!("{}/sync-cookies", app.notebooks.server);
    let mut request = app.notebooks.client.post(url).timeout(SERVICE_TIMEOUT).json(&body);
    if let Some(agent) = agent {
        request = request.header(header::USER_AGENT, agent);
    }
    let answered = async {
        let answer = request.send().await.map_err(|error| error.to_string())?;
        Ok::<_, String>((answer.status(), read(answer).await?))
    };
    match answered.await {
        Ok((status, body)) => Ok((status, [(header::CONTENT_TYPE, "application/json")], body).into_response()),
        Err(error) => {
            tracing::warn!("no answer from NotebookLM: {error}");
            answer(502, json!({ "success": false, "error": "The NotebookLM server cannot be reached" }))
        }
    }
}

/// Says when someone has to sign in again, for as long as the browser listens.
pub async fn events(State(app): State<Shared>, Query(query): Query<HashMap<String, String>>) -> Answer {
    /// A server that is alive says something in this time.
    const SILENCE: Duration = Duration::from_secs(300);
    let wrong = |status: StatusCode, why: &'static str| {
        Ok((status, [(header::CONTENT_TYPE, "text/plain; charset=UTF-8")], why).into_response())
    };
    let Ok(place) = app.notebooks.listeners.clone().try_acquire_owned() else {
        return wrong(StatusCode::SERVICE_UNAVAILABLE, "too many listeners");
    };
    let token = query.get("user_token").map_or("", String::as_str);
    let url = format!("{}/auth-events", app.notebooks.server);
    let request = app.notebooks.client.get(url).query(&[("user_token", token)]).header(header::ACCEPT, "text/event-stream");
    let answer = match timeout(SERVICE_TIMEOUT, request.send()).await {
        Ok(Ok(answer)) if answer.status().is_success() => answer,
        Ok(Ok(_)) => return wrong(StatusCode::BAD_GATEWAY, "auth-events upstream error"),
        _ => return wrong(StatusCode::BAD_GATEWAY, "auth-events proxy error"),
    };
    let parts = futures_util::stream::unfold((answer, place), |(mut answer, place)| async {
        let part = timeout(SILENCE, answer.chunk()).await.ok()?.ok()??;
        Some((Ok::<_, std::convert::Infallible>(part), (answer, place)))
    });
    let headers = [
        (header::CONTENT_TYPE.as_str(), "text/event-stream"),
        (header::CACHE_CONTROL.as_str(), "no-cache, no-transform"),
        ("x-accel-buffering", "no"),
    ];
    Ok((headers, Body::from_stream(parts)).into_response())
}
