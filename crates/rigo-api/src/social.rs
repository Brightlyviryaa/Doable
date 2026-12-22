//! Signing in with GitHub and Google, and connecting accounts of GitHub.

use std::env::var;

use reqwest::{Client, RequestBuilder, Url, redirect::Policy};
use serde_json::{Value, json};

use crate::{App, http::Failure, limits::{MAX_SOCIAL_ANSWER, SOCIAL_TIMEOUT}, params};

/// Where the services are. Tests have their own.
pub struct Hosts {
    pub github: String,
    pub github_api: String,
    pub google: String,
    pub google_token: String,
    pub google_user: String,
}

impl Default for Hosts {
    fn default() -> Self {
        Self {
            github: "https://github.com".into(),
            github_api: "https://api.github.com".into(),
            google: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            google_token: "https://oauth2.googleapis.com/token".into(),
            google_user: "https://openidconnect.googleapis.com/v1/userinfo".into(),
        }
    }
}

/// Where the services send someone back to.
pub struct Returns {
    pub login: String,
    pub copilot: String,
    pub repository: String,
    pub google: String,
}

pub struct Social {
    pub client: Client,
    pub hosts: Hosts,
    pub returns: Returns,
    /// Id and secret. They may also be in the database, from the setup.
    pub github: Option<(String, String)>,
    pub google: Option<(String, String)>,
}

/// Who a service says someone is.
pub struct Person {
    pub id: String,
    pub login: String,
    pub name: String,
    /// One that the service has checked.
    pub email: Option<String>,
    pub avatar: Option<String>,
    pub token: String,
}

/// `name=value&...`
pub fn encode(values: &[(&str, &str)]) -> String {
    let url = Url::parse_with_params("http://x/", values);
    url.ok().and_then(|url| url.query().map(str::to_owned)).unwrap_or_default()
}

impl Social {
    pub fn new(
        hosts: Hosts,
        returns: Returns,
        github: Option<(String, String)>,
        google: Option<(String, String)>,
    ) -> Result<Self, reqwest::Error> {
        // GitHub wants to know who asks.
        let client = Client::builder().user_agent("rigo-api").timeout(SOCIAL_TIMEOUT).redirect(Policy::none()).build()?;
        Ok(Self { client, hosts, returns, github, google })
    }

    pub fn from_env() -> Result<Self, reqwest::Error> {
        let text = |name: &str| var(name).ok().filter(|text| !text.is_empty());
        let or = |name: &str, path: &str| text(name).unwrap_or_else(|| format!("http://localhost:4000{path}"));
        let returns = Returns {
            login: or("GITHUB_REDIRECT_URI", "/oauth/github/login/callback"),
            copilot: or("GITHUB_COPILOT_REDIRECT_URI", "/oauth/github/copilot/callback"),
            repository: or("GITHUB_REPO_REDIRECT_URI", "/oauth/github/repo/callback"),
            google: or("GOOGLE_REDIRECT_URI", "/auth/google/callback"),
        };
        let github = text("GITHUB_CLIENT_ID").zip(text("GITHUB_CLIENT_SECRET"));
        let google = text("GOOGLE_CLIENT_ID").zip(text("GOOGLE_CLIENT_SECRET"));
        Self::new(Hosts::default(), returns, github, google)
    }

    async fn ask(&self, request: RequestBuilder) -> Result<Value, Failure> {
        let mut response = request.header("accept", "application/json").send().await?.error_for_status()?;
        let mut body = Vec::new();
        while let Some(part) = response.chunk().await? {
            if body.len() + part.len() > MAX_SOCIAL_ANSWER {
                return Err("the answer is too long".into());
            }
            body.extend_from_slice(&part);
        }
        Ok(serde_json::from_slice(&body)?)
    }
}

/// The id and the secret of one, from the environment or from the setup.
async fn keys(app: &App, given: &Option<(String, String)>, name: &str) -> Result<(String, String), Failure> {
    if let Some(keys) = given {
        return Ok(keys.clone());
    }
    let id = setting(app, &format!("setup.{name}_client_id")).await?;
    let secret = setting(app, &format!("setup.{name}_client_secret")).await?;
    let (Some(id), Some(secret)) = (id, secret) else { return Err(format!("{name} is not set up").into()) };
    Ok((id, app.vault.unseal(&secret)?))
}

async fn google_keys(app: &App) -> Result<(String, String), Failure> {
    keys(app, &app.auth.social.google, "google").await
}

pub async fn github_keys(app: &App) -> Result<(String, String), Failure> {
    keys(app, &app.auth.social.github, "github").await
}

pub async fn google_address(app: &App, state: &str) -> Result<String, Failure> {
    let social = &app.auth.social;
    let (id, _) = google_keys(app).await?;
    let query = encode(&[
        ("client_id", &id), ("redirect_uri", &social.returns.google), ("response_type", "code"),
        ("scope", "openid email profile"), ("prompt", "select_account"), ("state", state),
    ]);
    Ok(format!("{}?{query}", social.hosts.google))
}

pub async fn google_person(app: &App, code: &str) -> Result<Person, Failure> {
    let (id, secret) = google_keys(app).await?;
    let social = &app.auth.social;
    let form = [
        ("code", code), ("client_id", &id), ("client_secret", &secret), ("redirect_uri", &social.returns.google),
        ("grant_type", "authorization_code"),
    ];
    let answer = social.ask(social.client.post(&social.hosts.google_token).form(&form)).await?;
    let token = answer["access_token"].as_str().ok_or("Google gave no token")?;
    let person = social.ask(social.client.get(&social.hosts.google_user).bearer_auth(token)).await?;
    let text = |name: &str| person[name].as_str().map(str::to_owned);
    Ok(Person {
        id: text("sub").ok_or("Google did not say who it is")?,
        login: String::new(),
        name: text("name").unwrap_or_default(),
        email: text("email").filter(|_| person["email_verified"] == true),
        avatar: text("picture"),
        token: token.to_owned(),
    })
}

/// A text that the setup saved.
pub async fn setting(app: &App, name: &str) -> Result<Option<String>, Failure> {
    let row = app.db.one("SELECT value FROM platform_config WHERE key = $1", params![name]).await?;
    Ok(row.and_then(|row| row["value"].as_str().filter(|text| !text.is_empty()).map(str::to_owned)))
}

pub async fn github_address(app: &App, back: &str, scope: &str, state: &str) -> Result<String, Failure> {
    let (id, _) = github_keys(app).await?;
    let query = encode(&[("client_id", &id), ("redirect_uri", back), ("scope", scope), ("state", state)]);
    Ok(format!("{}/login/oauth/authorize?{query}", app.auth.social.hosts.github))
}

pub async fn github_person(app: &App, code: &str, back: &str) -> Result<Person, Failure> {
    let (id, secret) = github_keys(app).await?;
    let social = &app.auth.social;
    let body = json!({ "client_id": id, "client_secret": secret, "code": code, "redirect_uri": back });
    let url = format!("{}/login/oauth/access_token", social.hosts.github);
    let answer = social.ask(social.client.post(url).json(&body)).await?;
    let Some(token) = answer["access_token"].as_str() else {
        let reason = answer["error_description"].as_str().unwrap_or("GitHub gave no token");
        return Err(reason.into());
    };
    let get = |path: &str| social.ask(social.client.get(format!("{}{path}", social.hosts.github_api)).bearer_auth(token));
    let person = get("/user").await?;
    // Only an address that is checked says whose account it is. Without the right
    // to list them, there is the one on the profile, which must be one of those.
    let email = match get("/user/emails").await {
        Ok(emails) => {
            let checked = || emails.as_array().into_iter().flatten().filter(|email| email["verified"] == true);
            checked().find(|email| email["primary"] == true).or_else(|| checked().next()).map(|email| email["email"].clone())
        }
        Err(_) => Some(person["email"].clone()),
    };
    let text = |name: &str| person[name].as_str().filter(|text| !text.is_empty()).map(str::to_owned);
    let login = text("login").ok_or("GitHub did not say who it is")?;
    Ok(Person {
        id: person["id"].as_i64().ok_or("GitHub did not say who it is")?.to_string(),
        name: text("name").unwrap_or_else(|| login.clone()),
        login,
        email: email.as_ref().and_then(Value::as_str).map(str::to_owned),
        avatar: text("avatar_url"),
        token: token.to_owned(),
    })
}
