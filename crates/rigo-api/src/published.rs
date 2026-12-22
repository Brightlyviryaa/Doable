//! Sites that people published: where they are, and how to take them down.

use std::path::Path;

use reqwest::Method;
use serde_json::Value;
use tokio::fs;
use uuid::Uuid;

use crate::{
    App, Shared, cloudflare,
    deploy::server::{self, Server},
    http::Failure,
    sites::Sites,
};

/// The name of a site, with which its address begins. It is also that of a folder.
fn is_label(name: &str) -> bool {
    let known = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-';
    (1..=63).contains(&name.len()) && name.bytes().all(known)
}

impl Sites {
    /// What the address of a site begins with.
    pub fn label(&self, subdomain: &str, preview: bool) -> String {
        format!("{}{}{subdomain}", self.prefix, if preview { "p-" } else { "" })
    }

    pub fn host(&self, subdomain: &str, preview: bool) -> String {
        format!("{}.{}", self.label(subdomain, preview), self.domain)
    }
}

/// What a project has on this server that visitors can reach.
pub struct Site {
    project: Uuid,
    subdomain: String,
    server: Server,
}

/// What went wrong while a site was taken down.
#[derive(Default)]
pub struct Left {
    pub dns: Option<String>,
    pub files: Option<String>,
}

impl Site {
    /// None if the project was never published.
    pub async fn find(app: &Shared, project: Uuid) -> Result<Option<Self>, Failure> {
        let server = Server::find(app, project).await?;
        Ok(server.map(|server| Self { project, subdomain: server.subdomain.clone(), server }))
    }

    pub fn subdomain(&self) -> &str {
        &self.subdomain
    }

    /// Stops what runs and removes what visitors could see. Does as much as it can.
    pub async fn take_down(&self, app: &Shared) -> Left {
        let mut left = Left::default();
        if let Err(why) = self.server.remove(app).await {
            tracing::warn!("cannot stop the server of project {}: {why}", self.project);
        }
        if let Err(why) = app.sites.forget(&self.subdomain).await {
            tracing::warn!("cannot remove the route to project {}: {why}", self.project);
        }
        left.dns = self.remove_names(app).await.err();
        left.files = self.remove_files(&app.sites).await.err();
        for why in [&left.dns, &left.files].into_iter().flatten() {
            tracing::warn!("cannot take down all of project {}: {why}", self.project);
        }
        left
    }

    async fn remove_names(&self, app: &App) -> Result<(), String> {
        const UNREADABLE: &str = "cannot read the settings of the platform";
        let mode = cloudflare::setting(app, "dns_mode").await.map_err(|_| UNREADABLE)?;
        // One name for all sites stays.
        if mode.as_deref() == Some("wildcard") {
            return Ok(());
        }
        let token = cloudflare::token(app).await.map_err(|_| UNREADABLE)?.text;
        let mut result = Ok(());
        for preview in [false, true] {
            let host = app.sites.host(&self.subdomain, preview);
            if let Err(why) = app.cloudflare.remove(token.as_deref(), &host).await {
                result = Err(why);
            }
        }
        result
    }

    async fn remove_files(&self, sites: &Sites) -> Result<(), String> {
        if !is_label(&self.subdomain) {
            return Err("its name is not one of a site".into());
        }
        let mut errors = Vec::new();
        for preview in [false, true] {
            // Sites with an address of their own have the prefix of the server.
            let plain = format!("{}{}", if preview { "p-" } else { "" }, self.subdomain);
            for name in [sites.label(&self.subdomain, preview), plain] {
                if let Err(error) = fs::remove_dir_all(Path::new(&sites.folder).join(name)).await
                    && error.kind() != std::io::ErrorKind::NotFound
                {
                    errors.push(error.to_string());
                }
            }
        }
        errors.dedup();
        if errors.is_empty() { Ok(()) } else { Err(errors.join("; ")) }
    }
}

impl Sites {
    /// Caddy no longer passes requests on to the server of an app.
    pub(crate) async fn forget(&self, subdomain: &str) -> Result<(), String> {
        let Some(caddy) = self.caddy.as_ref().filter(|_| is_label(subdomain)) else { return Ok(()) };
        let request = caddy.client.request(Method::DELETE, format!("{}/id/doable-app-{subdomain}", caddy.url));
        // It refuses requests that do not say where they come from.
        match request.header("origin", &caddy.url).send().await {
            Ok(answer) if answer.status().is_success() || answer.status() == 404 => Ok(()),
            Ok(answer) => Err(format!("Caddy answered {}", answer.status())),
            // There may be none.
            Err(error) if error.is_connect() => Ok(()),
            Err(error) => Err(error.to_string()),
        }
    }

    /// Caddy passes requests on to the server of an app. False if there is no Caddy.
    pub(crate) async fn route(&self, subdomain: &str, host: &str, port: u16) -> Result<bool, String> {
        self.forget(subdomain).await?;
        let Some(caddy) = self.caddy.as_ref().filter(|_| is_label(subdomain)) else { return Ok(false) };
        let route = server::route(subdomain, host, port, &self.publishing.api);
        let request = caddy.client.put(format!("{}{ROUTES}/0", caddy.url)).header("origin", &caddy.url).json(&route);
        match request.send().await {
            Ok(answer) if answer.status().is_success() => Ok(true),
            Ok(answer) => Err(format!("Caddy answered {}", answer.status())),
            Err(error) if error.is_connect() => Ok(false),
            Err(error) => Err(error.to_string()),
        }
    }

    /// The names of the routes that Caddy has, if it can be asked.
    pub(crate) async fn routes(&self) -> Option<Vec<String>> {
        let caddy = self.caddy.as_ref()?;
        let answer = caddy.client.get(format!("{}{ROUTES}", caddy.url)).header("origin", &caddy.url).send().await.ok()?;
        let routes: Value = answer.error_for_status().ok()?.json().await.ok()?;
        Some(routes.as_array()?.iter().filter_map(|route| route["@id"].as_str().map(str::to_owned)).collect())
    }
}

const ROUTES: &str = "/config/apps/http/servers/srv0/routes";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_sites() {
        for name in ["", "..", "a/b", "A", "a.b"] {
            assert!(!is_label(name), "{name}");
        }
        assert!(is_label("portfolio-page-x7k2m"));
    }
}
