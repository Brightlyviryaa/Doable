//! What GitHub says about users and repositories.

use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

use crate::{App, limits::MAX_GITHUB_ANSWER, social::github_keys};

/// Why GitHub did not do it.
#[derive(Debug)]
pub struct Refused {
    /// Nothing when it was not reached.
    pub status: Option<StatusCode>,
    pub reason: String,
}

impl Refused {
    fn new(reason: &str) -> Self {
        Self { status: None, reason: reason.into() }
    }
}

async fn ask(app: &App, token: &str, method: Method, path: &str, body: Option<Value>) -> Result<Value, Refused> {
    let social = &app.auth.social;
    let mut request = social.client.request(method, format!("{}{path}", social.hosts.github_api));
    request = request.bearer_auth(token).header("accept", "application/vnd.github+json");
    request = request.header("x-github-api-version", "2022-11-28");
    if let Some(body) = body {
        request = request.json(&body);
    }
    let unreachable = |_| Refused::new("GitHub cannot be reached");
    let mut answer = request.send().await.map_err(unreachable)?;
    let status = answer.status();
    let mut bytes = Vec::new();
    while let Some(part) = answer.chunk().await.map_err(unreachable)? {
        if bytes.len() + part.len() > MAX_GITHUB_ANSWER {
            return Err(Refused::new("GitHub answered too much"));
        }
        bytes.extend_from_slice(&part);
    }
    let body: Value = serde_json::from_slice(&bytes).unwrap_or_default();
    if status.is_success() {
        return Ok(body);
    }
    let reason = body["message"].as_str().or(status.canonical_reason()).unwrap_or_default();
    Err(Refused { status: Some(status), reason: format!("GitHub API error ({}): {reason}", status.as_u16()) })
}

/// The name of whoever a token is of.
pub async fn login(app: &App, token: &str) -> Result<String, Refused> {
    let user = ask(app, token, Method::GET, "/user", None).await?;
    user["login"].as_str().map(str::to_owned).ok_or_else(|| Refused::new("GitHub did not say who it is"))
}

/// Up to 100, the last changed ones first.
pub async fn repositories(app: &App, token: &str) -> Result<Vec<Value>, Refused> {
    let found = ask(app, token, Method::GET, "/user/repos?sort=updated&per_page=100", None).await?;
    let show = |one: &Value| {
        json!({
            "id": one["id"], "name": one["name"], "fullName": one["full_name"], "private": one["private"],
            "htmlUrl": one["html_url"], "defaultBranch": one["default_branch"], "description": one["description"],
        })
    };
    Ok(found.as_array().into_iter().flatten().map(show).collect())
}

pub async fn repository(app: &App, token: &str, owner: &str, name: &str) -> Result<Value, Refused> {
    ask(app, token, Method::GET, &format!("/repos/{owner}/{name}"), None).await
}

/// Makes a repository for whoever the token is of, or finds the one with that name.
pub async fn create(app: &App, token: &str, name: &str, description: &str, private: bool) -> Result<Value, Refused> {
    let body = json!({ "name": name, "description": description, "private": private, "auto_init": false });
    match ask(app, token, Method::POST, "/user/repos", Some(body)).await {
        Err(Refused { status: Some(StatusCode::UNPROCESSABLE_ENTITY), reason }) => {
            let owner = login(app, token).await?;
            repository(app, token, &owner, name).await.map_err(|_| Refused::new(&reason))
        }
        answer => answer,
    }
}

/// The last commit of a branch.
pub async fn last_commit(app: &App, token: &str, owner: &str, name: &str, branch: &str) -> Result<Value, Refused> {
    ask(app, token, Method::GET, &format!("/repos/{owner}/{name}/commits/{branch}"), None).await
}

/// Takes back what a user allowed, so that GitHub asks again which account it is.
pub async fn revoke(app: &App, token: &str) -> bool {
    let Ok((id, secret)) = github_keys(app).await else { return false };
    let social = &app.auth.social;
    let url = format!("{}/applications/{id}/grant", social.hosts.github_api);
    let request = social.client.delete(url).basic_auth(id, Some(secret)).json(&json!({ "access_token": token }));
    // The last one: it was not allowed any more.
    request.send().await.is_ok_and(|answer| matches!(answer.status().as_u16(), 204 | 404))
}
