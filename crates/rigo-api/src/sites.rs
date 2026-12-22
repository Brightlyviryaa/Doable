//! The configuration of Caddy, which serves published sites under their own
//! domains.

use std::{fmt::Write, path::PathBuf, process::Stdio};

use serde_json::Value;
use tokio::{fs, process::Command, sync::Mutex, time::timeout};

use crate::{deploy::Publishing, limits::RELOAD_TIMEOUT};

pub struct Caddy {
    pub client: reqwest::Client,
    pub url: String,
}

pub struct Sites {
    /// Where domains must point, if this server can have any.
    pub target: Option<String>,
    pub folder: String,
    /// What sites get a name under.
    pub domain: String,
    pub api_port: u16,
    pub caddyfile: PathBuf,
    /// Makes Caddy read its file again.
    pub reload: Vec<String>,
    /// What the addresses of all sites here begin with.
    pub prefix: String,
    /// Where Caddy takes changes, which apps with a server of their own need.
    pub caddy: Option<Caddy>,
    /// Held while the file is changed.
    pub lock: Mutex<()>,
    pub publishing: Publishing,
    /// Held while a server of a project is started or stopped.
    pub servers: Mutex<()>,
    /// What those servers say, if systemd does not keep it.
    pub logs: PathBuf,
}

const HEADERS: &str = r#"
        try_files {path} /index.html
        file_server
        header {
            X-Frame-Options SAMEORIGIN
            X-Content-Type-Options nosniff
            Referrer-Policy strict-origin-when-cross-origin
            Permissions-Policy "camera=(), microphone=(), geolocation=()"
            Content-Security-Policy "default-src 'self'; script-src 'self' 'unsafe-inline' 'unsafe-eval' https://cdn.jsdelivr.net https://unpkg.com https://cdnjs.cloudflare.com; style-src 'self' 'unsafe-inline' https://fonts.googleapis.com https://cdn.jsdelivr.net; font-src 'self' https://fonts.gstatic.com https://cdn.jsdelivr.net; img-src 'self' data: blob: https:; connect-src 'self' https:; media-src 'self' blob: data:; frame-src 'self' https:; object-src 'none'; base-uri 'self'"
            Strict-Transport-Security "max-age=31536000; includeSubDomains"
        }
        encode gzip
    }
"#;

impl Sites {
    /// Each domain comes with the `subdomain` of its project.
    pub fn config(&self, domains: &[Value]) -> String {
        let (folder, port) = (&self.folder, self.api_port);
        let own = self.domain.replace('.', r"\.");
        let mut config = format!(
            r#"{{
    auto_https off
    admin 127.0.0.1:2019
}}

:8080 {{
    bind 127.0.0.1

    # Sites under {}
    @has_subdomain {{
        header_regexp subdomain Host ^([a-z0-9][-a-z0-9]*)\.{own}$
    }}

    # What sites use of integrations. The API checks their token.
    handle_path /__doable/connector-proxy/* {{
        reverse_proxy 127.0.0.1:{port} {{
            header_up X-Forwarded-Proto https
            header_up X-Forwarded-Host {{http.request.host}}
        }}
        rewrite * /__doable/connector-proxy{{path}}
    }}

    handle @has_subdomain {{
        root * {folder}/{{re.subdomain.1}}/live{HEADERS}"#,
            self.domain
        );
        for site in domains {
            let [domain, subdomain] = ["domain", "subdomain"].map(|name| site[name].as_str().unwrap_or_default());
            let name = domain.replace(|c: char| !c.is_ascii_alphanumeric(), "_");
            // Writing to a string does not fail.
            let _ = write!(
                config,
                "
    @cd_{name} host {domain}
    handle @cd_{name} {{
        root * {folder}/{}/live{HEADERS}",
                self.label(subdomain, false)
            );
        }
        config + "
    handle {
        respond \"Not Found\" 404
    }
}
"
    }

    pub async fn apply(&self, domains: &[Value]) -> Result<(), String> {
        let write = fs::write(&self.caddyfile, self.config(domains)).await;
        write.map_err(|error| format!("{}: {error}", self.caddyfile.display()))?;
        let Some((program, args)) = self.reload.split_first() else { return Ok(()) };
        let reload = Command::new(program).args(args).stdin(Stdio::null()).kill_on_drop(true).output();
        match timeout(RELOAD_TIMEOUT, reload).await {
            Ok(Ok(output)) if output.status.success() => Ok(()),
            Ok(Ok(output)) => Err(format!("{program}: {}", String::from_utf8_lossy(&output.stderr).trim())),
            Ok(Err(error)) => Err(format!("{program}: {error}")),
            Err(_) => Err(format!("{program} took too long")),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn sites() -> Sites {
        Sites {
            target: None, folder: "/sites".into(), domain: "sites.example".into(), api_port: 4000, caddyfile: PathBuf::new(), reload: Vec::new(),
            prefix: "t-".into(), caddy: None, lock: Mutex::default(), servers: Mutex::default(), logs: PathBuf::new(),
            publishing: Publishing::new("", "", "", String::new()),
        }
    }
}
