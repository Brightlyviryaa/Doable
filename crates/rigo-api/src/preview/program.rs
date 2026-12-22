//! Programs that run the code of a project: Vite or Next.js, for the preview or
//! to build it.

use std::{collections::VecDeque, env::var, path::Path};

use indexmap::IndexMap;
use rigo_vault::{Host, JailedProcess, ResourceLimits, SpawnOptions, StdioMode, Vault, VaultOptions, sandbox::SpawnPlan};
use uuid::Uuid;

use super::{Previews, owners::Part};
use crate::{Shared, sandbox::About};

/// What a program said, the start and the end of it.
pub struct Heard {
    /// Of each.
    limit: usize,
    first: String,
    last: VecDeque<String>,
    size: usize,
    left_out: usize,
}

impl Heard {
    pub fn new(limit: usize) -> Self {
        Self { limit, first: String::new(), last: VecDeque::new(), size: 0, left_out: 0 }
    }

    pub fn add(&mut self, line: &str) {
        if self.last.is_empty() && self.first.len() + line.len() < self.limit {
            self.first.push_str(line);
            self.first.push('\n');
            return;
        }
        let end = (0..=line.len().min(self.limit)).rev().find(|end| line.is_char_boundary(*end)).unwrap_or(0);
        self.left_out += line.len() - end;
        self.size += end + 1;
        self.last.push_back(line[..end].to_owned());
        while self.size > self.limit && self.last.len() > 1 {
            let gone = self.last.pop_front().map_or(0, |line| line.len() + 1);
            (self.size, self.left_out) = (self.size - gone, self.left_out + gone);
        }
    }

    pub fn text(&self) -> String {
        let last = self.last.iter().map(String::as_str).collect::<Vec<_>>().join("\n");
        if self.left_out == 0 {
            return format!("{}{last}", self.first);
        }
        format!("{}…[truncated {} chars]…\n{last}", self.first, self.left_out)
    }
}

/// What such a program finds of the environment of this one, which has secrets.
pub fn environment(more: IndexMap<String, String>) -> IndexMap<String, String> {
    let kept = ["PATH", "HOME", "USER", "LANG", "LC_ALL", "TZ", "TERM", "SHELL"];
    let kept = kept.iter().filter_map(|name| Some(((*name).to_owned(), var(name).ok().filter(|value| !value.is_empty())?)));
    let mut all: IndexMap<_, _> = kept.collect();
    all.extend(more);
    if let Some(proxy) = var("BUILD_HTTP_PROXY").ok().filter(|proxy| !proxy.is_empty()) {
        for name in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy", "npm_config_proxy", "npm_config_https_proxy", "PIP_PROXY"] {
            all.insert(name.into(), proxy.clone());
        }
        for name in ["NO_PROXY", "no_proxy"] {
            all.insert(name.into(), "127.0.0.1,localhost,::1".into());
        }
    }
    all
}

/// One start of Node.
pub struct Program<'a> {
    pub part: Part,
    pub project: Uuid,
    pub folder: &'a Path,
    pub workspace: &'a str,
    pub owner: Option<u32>,
    pub args: Vec<String>,
    pub env: IndexMap<String, String>,
}

impl Program<'_> {
    /// The most that it may use: memory, processor time and processes.
    fn limits(&self) -> ResourceLimits {
        let (names, usual) = if self.part == Part::Preview {
            (["VITE_MEMORY_MAX", "VITE_CPU_QUOTA", "VITE_TASKS_MAX"], ["256M", "50%", "128"])
        } else {
            (["BUILD_MEMORY_MAX", "BUILD_CPU_QUOTA", "BUILD_TASKS_MAX"], ["1G", "100%", "512"])
        };
        if self.part == Part::Data {
            return ResourceLimits { memory_max: "1G".into(), cpu_quota: "100%".into(), tasks_max: 64 };
        }
        let limit = |at: usize| var(names[at]).ok().filter(|value| !value.is_empty()).unwrap_or_else(|| usual[at].into());
        ResourceLimits { memory_max: limit(0), cpu_quota: limit(1), tasks_max: limit(2).parse().unwrap_or(512) }
    }

    /// In the sandbox for commands, which hides the files of the server.
    async fn start_inside(self, app: &Shared, profile: &str) -> Result<JailedProcess, String> {
        let root = self.folder.to_string_lossy();
        let inside = |text: &str| match text.strip_prefix(&*root) {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("/work{rest}"),
            _ => text.to_owned(),
        };
        let args: Vec<_> = self.args.iter().map(|arg| inside(arg)).collect();
        let extra = self.env.into_iter().map(|(name, value)| (name, value.replace(&format!("{root}/"), "/work/"))).collect();
        let about = About { root: self.folder.into(), owner: self.owner, extra };
        app.sandbox.open(app, self.workspace, profile, &about, "node", &args).await
    }

    pub async fn start(self, app: &Shared) -> Result<JailedProcess, String> {
        let on = |name: &str, value: &str| var(name).is_ok_and(|is| is == value);
        let (switch, profile) =
            if self.part == Part::Preview { ("DOABLE_SANDBOX_VITE", "vite-preview") } else { ("DOABLE_SANDBOX_BUILD", "build") };
        if on(switch, "1") {
            return self.start_inside(app, profile).await;
        }
        self.start_here(&app.previews).await
    }

    /// As the user of the project, with limits.
    pub async fn start_here(self, previews: &Previews) -> Result<JailedProcess, String> {
        let on = |name: &str, value: &str| var(name).is_ok_and(|is| is == value);
        let is_data = self.part == Part::Data;
        let stdio = if is_data { StdioMode::Both } else { StdioMode::Pipe };
        let limits = self.limits();
        let env = environment(self.env);
        let (mut program, mut args) = ("node".to_owned(), self.args);
        if let Some(owner) = self.owner {
            let place = (self.project, self.folder, self.part);
            (program, args) = previews.owners.command(owner, place, &args, &env).await?;
        }
        if self.part == Part::Preview && on("DOABLE_DEV_SECCOMP", "on") {
            let limits = [
                "--scope", "--quiet", "--collect=yes", "--property=SystemCallFilter=~@debug @module @mount @raw-io @reboot @swap @privileged",
                "--property=NoNewPrivileges=yes", "--property=RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6", "--", &program,
            ];
            args = limits.iter().map(|limit| (*limit).to_owned()).chain(args).collect();
            program = "systemd-run".into();
        }
        let bare = |env| SpawnPlan::unconfined(&program, &args, env).start(self.folder, stdio).map_err(|error| error.to_string());
        if on("DOABLE_HARDENING", "off") {
            return bare(env);
        }
        let vault = previews.vault.get_or_init(|| Vault::new(Host::current(), VaultOptions::default())).await;
        let mut options = SpawnOptions::new(self.folder);
        // The database says itself what it may open.
        options.jail = (!is_data).then(|| self.folder.into());
        (options.lock_configs, options.block_child_process, options.block_outbound_net) = (false, false, is_data);
        options.stdio = stdio;
        options.env = env.clone();
        options.resource_limits = Some(limits);
        match vault.spawn(&program, &args, &options).await {
            Ok(process) => Ok(process),
            Err(error) => {
                tracing::warn!("what runs for project {} has no limits: {error}", self.project);
                bare(env)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_start_and_the_end_are_kept() {
        let mut heard = Heard::new(1500);
        heard.add("first");
        assert_eq!(heard.text(), "first\n");
        for number in 0..10_000 {
            heard.add(&format!("line {number}"));
        }
        let text = heard.text();
        assert!(text.starts_with("first\nline 0\n") && text.ends_with("line 9999") && text.contains("[truncated"));
        assert!(text.len() < 3200);
    }
}
