//! Sites that people published: where they are, and how to take them down.

use std::path::Path;

use reqwest::Method;
use rigo_common::db::Error;
use serde_json::Value;
use tokio::fs;
use uuid::Uuid;

use crate::{
    App, cloudflare,
    limits::{MAX_STATE, SYSTEM_TIMEOUT},
    params,
    run::run,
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
    /// What runs, for apps that have a server of their own.
    unit: Option<String>,
}

/// What went wrong while a site was taken down.
#[derive(Default)]
pub struct Left {
    pub dns: Option<String>,
    pub files: Option<String>,
}

impl Site {
    /// None if the project was never published.
    pub async fn find(app: &App, project: Uuid) -> Result<Option<Self>, Error> {
        const QUERY: &str = "
            SELECT p.subdomain, r.systemd_unit AS unit
            FROM projects p LEFT JOIN project_runtime r ON r.project_id = p.id AND r.runtime_kind = 'process'
            WHERE p.id = $1 AND p.subdomain <> ''";
        let text = |value: &Value| value.as_str().map(str::to_owned);
        let row = app.db.one(QUERY, params![project]).await?;
        Ok(row.and_then(|row| Some(Self { project, subdomain: text(&row["subdomain"])?, unit: text(&row["unit"]) })))
    }

    pub fn subdomain(&self) -> &str {
        &self.subdomain
    }

    /// Stops what runs and removes what visitors could see. Does as much as it can.
    pub async fn take_down(&self, app: &App) -> Left {
        let mut left = Left::default();
        if let Err(why) = self.stop(app).await {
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

    async fn stop(&self, app: &App) -> Result<(), String> {
        let system = async |program: &str, args: &[&str]| {
            let output = run("/".as_ref(), program, args, SYSTEM_TIMEOUT).await?;
            if output.ok { Ok(()) } else { Err(output.error) }
        };
        match &self.unit {
            Some(unit) if unit.starts_with("doable-app@") => system("systemctl", &["disable", "--now", "--", unit]).await,
            Some(unit) if unit.starts_with("doable-proc:") => {
                let folder = app.projects.join(self.project.to_string()).join("dist-server");
                let Some(process) = process_in(&folder).await else { return Ok(()) };
                system("kill", &["-TERM", "--", &format!("-{process}")]).await
            }
            _ => Ok(()),
        }
    }
}

/// The server that runs in a folder. The app can write the file with its number,
/// so the number only counts if that process really runs there.
async fn process_in(folder: &Path) -> Option<u32> {
    let file = folder.join(".doable-runtime.json");
    if fs::metadata(&file).await.ok()?.len() > MAX_STATE {
        return None;
    }
    let state: Value = serde_json::from_slice(&fs::read(&file).await.ok()?).ok()?;
    let process = state["pid"].as_u64().and_then(|id| u32::try_from(id).ok()).filter(|id| *id > 1)?;
    let runs_in = fs::read_link(format!("/proc/{process}/cwd")).await.ok()?;
    (runs_in == fs::canonicalize(folder).await.ok()?).then_some(process)
}

impl Sites {
    /// Caddy no longer passes requests on to the server of an app.
    async fn forget(&self, subdomain: &str) -> Result<(), String> {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_servers_in_their_folder_are_stopped() {
        for name in ["", "..", "a/b", "A", "a.b"] {
            assert!(!is_label(name), "{name}");
        }
        assert!(is_label("portfolio-page-x7k2m"));

        let folder = std::env::temp_dir().join(format!("rigo-{}", Uuid::new_v4()));
        std::fs::create_dir(&folder).unwrap();
        let mut child = std::process::Command::new("sleep").arg("30").current_dir(&folder).spawn().unwrap();
        let write = |id: u32| std::fs::write(folder.join(".doable-runtime.json"), format!("{{\"pid\":{id}}}")).unwrap();
        write(child.id());
        assert_eq!(process_in(&folder).await, Some(child.id()));
        // That is this test, somewhere else.
        write(std::process::id());
        assert_eq!(process_in(&folder).await, None);
        child.kill().unwrap();
        child.wait().unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
