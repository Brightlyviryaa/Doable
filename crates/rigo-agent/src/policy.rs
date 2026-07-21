//! What the AI may do: one policy for everyone, with overrides per user.

use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

use parking_lot::RwLock;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::limits::{MAX_POLICY_USERS, MAX_RATE_PER_MINUTE};

#[derive(Debug, thiserror::Error)]
pub enum PolicyError {
    #[error("invalid policy: {0}")]
    Invalid(#[from] serde_json::Error),
    #[error("invalid pattern: {0}")]
    Pattern(#[from] regex::Error),
    #[error("rate limits must not exceed {MAX_RATE_PER_MINUTE} per minute")]
    Rate,
    #[error("too many users have their own policy")]
    TooManyUsers,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    #[serde(rename = "sandbox.commands.allowed")]
    pub commands_allowed: Vec<String>,
    #[serde(rename = "sandbox.commands.blocked")]
    pub commands_blocked: Vec<String>,
    #[serde(rename = "sandbox.commands.blockAll")]
    pub commands_block_all: bool,
    #[serde(rename = "sandbox.commands.blockNetwork")]
    pub commands_block_network: bool,
    #[serde(rename = "sandbox.paths.traversalPatterns")]
    pub traversal_patterns: Vec<String>,
    #[serde(rename = "sandbox.paths.readOnlyRoots")]
    pub read_only_roots: Vec<String>,
    /// 0 means no limit.
    #[serde(rename = "sandbox.files.maxWriteBytes")]
    pub max_write_bytes: u64,
    #[serde(rename = "sandbox.files.allowedExtensions")]
    pub allowed_extensions: Option<Vec<String>>,
    #[serde(rename = "sandbox.files.blockedExtensions")]
    pub blocked_extensions: Option<Vec<String>>,
    #[serde(rename = "sandbox.urls.allowlist")]
    pub url_allowlist: Vec<String>,
    #[serde(rename = "sandbox.urls.denylist")]
    pub url_denylist: Vec<String>,
    #[serde(rename = "sandbox.urls.blockAll")]
    pub urls_block_all: bool,
    #[serde(rename = "sandbox.mcp.enabled")]
    pub mcp_enabled: bool,
    #[serde(rename = "sandbox.mcp.allowedServers")]
    pub mcp_allowed_servers: Vec<String>,
    #[serde(rename = "sandbox.mcp.blockedTools")]
    pub mcp_blocked_tools: Vec<String>,
    #[serde(rename = "sandbox.customTools.enabled")]
    pub custom_tools_enabled: bool,
    #[serde(rename = "sandbox.customTools.allowed")]
    pub custom_tools_allowed: Vec<String>,
    #[serde(rename = "sandbox.rateLimit.commandsPerMinute")]
    pub commands_per_minute: u32,
    #[serde(rename = "sandbox.rateLimit.writesPerMinute")]
    pub writes_per_minute: u32,
    #[serde(rename = "audit.log.permissions")]
    pub audit_permissions: bool,
    #[serde(rename = "user.suspended")]
    pub suspended: bool,
}

fn words(list: &str) -> Vec<String> {
    list.split_whitespace().map(Into::into).collect()
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            commands_allowed: words(
                "node npm npx yarn pnpm bun bunx git cat head tail less more wc ls dir find grep rg \
                 fd tree cp mv mkdir touch echo printf tee diff patch sort uniq sed awk cut tr which \
                 where type pwd cd pushd popd true false test get-childitem get-content set-content \
                 new-item copy-item move-item remove-item test-path select-string get-location \
                 set-location",
            ),
            commands_blocked: words(
                "sudo su doas pkexec runas rm rmdir del format mkfs dd shred kill killall pkill \
                 systemctl service sc useradd userdel usermod passwd chown chmod chgrp icacls cacls \
                 curl wget nc ncat netcat socat ssh scp sftp rsync telnet ftp nmap dig nslookup host \
                 apt apt-get yum dnf pacman brew snap flatpak pip pip3 gem cargo go docker podman \
                 kubectl containerd ctr crictl mount umount fdisk lsblk crontab at schtasks gcc g++ \
                 cc make cmake ld python python3 ruby perl lua php env printenv export set powershell \
                 pwsh cmd reg wmic net netsh",
            ),
            commands_block_all: false,
            commands_block_network: true,
            traversal_patterns: [
                r"\.\.\/",
                r"\.\.\\",
                r"~\/",
                r"\/etc\/",
                r"\/proc\/",
                r"\/sys\/",
                r"\/dev\/",
                r"\/tmp\/",
                r"\/var\/",
                r"\/root\/",
                r"\/home\/",
                r"C:\\Windows\\System32",
                r"\$HOME",
                r"\$\(",
                r"`[^`]+`",
                r">\s*\/",
                r">\s*\.\.",
            ]
            .map(Into::into)
            .into(),
            read_only_roots: Vec::new(),
            max_write_bytes: 10_000_000,
            allowed_extensions: None,
            blocked_extensions: None,
            url_allowlist: vec![".".into()],
            url_denylist: Vec::new(),
            urls_block_all: false,
            mcp_enabled: false,
            mcp_allowed_servers: Vec::new(),
            mcp_blocked_tools: Vec::new(),
            custom_tools_enabled: false,
            custom_tools_allowed: Vec::new(),
            commands_per_minute: 60,
            writes_per_minute: 120,
            audit_permissions: true,
            suspended: false,
        }
    }
}

/// How an override changes a list. A plain array replaces it.
#[derive(Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase", deny_unknown_fields)]
enum ListOverride {
    Extend {
        #[serde(default)]
        add: Vec<String>,
        #[serde(default)]
        remove: Vec<String>,
    },
    Replace {
        #[serde(default)]
        values: Vec<String>,
    },
}

impl ListOverride {
    fn apply(self, mut base: Vec<String>) -> Vec<String> {
        match self {
            Self::Replace { values } => values,
            Self::Extend { add, remove } => {
                for item in add.iter().map(|item| item.to_lowercase()) {
                    if !base.contains(&item) {
                        base.push(item);
                    }
                }
                let remove: BTreeSet<_> = remove.iter().map(|item| item.to_lowercase()).collect();
                base.retain(|item| !remove.contains(&item.to_lowercase()));
                base
            }
        }
    }
}

/// A policy with its patterns compiled.
#[derive(Debug)]
pub struct Rules {
    pub policy: Policy,
    pub(crate) traversal: Vec<Regex>,
    pub(crate) url_allow: Vec<Regex>,
    pub(crate) url_deny: Vec<Regex>,
}

impl Rules {
    fn new(policy: Policy) -> Result<Arc<Self>, PolicyError> {
        if policy.commands_per_minute.max(policy.writes_per_minute) > MAX_RATE_PER_MINUTE {
            return Err(PolicyError::Rate);
        }
        let compile = |patterns: &[String]| {
            patterns
                .iter()
                .map(|pattern| Regex::new(&format!("(?i:{pattern})")))
                .collect::<Result<Vec<_>, _>>()
        };
        Ok(Arc::new(Self {
            traversal: compile(&policy.traversal_patterns)?,
            url_allow: compile(&policy.url_allowlist)?,
            url_deny: compile(&policy.url_denylist)?,
            policy,
        }))
    }

    fn with_overrides(global: &Policy, overrides: &Map<String, Value>) -> Result<Arc<Self>, PolicyError> {
        let Value::Object(mut merged) = serde_json::to_value(global)? else {
            unreachable!("a struct serializes to an object")
        };
        for (key, value) in overrides {
            let value = match (merged.get(key), value) {
                (Some(Value::Array(base)), Value::Object(_)) => {
                    let base = serde_json::from_value(Value::Array(base.clone()))?;
                    let change: ListOverride = serde_json::from_value(value.clone())?;
                    change.apply(base).into()
                }
                _ => value.clone(),
            };
            merged.insert(key.clone(), value);
        }
        Self::new(serde_json::from_value(Value::Object(merged))?)
    }
}

struct UserPolicy {
    overrides: Map<String, Value>,
    rules: Arc<Rules>,
}

struct State {
    global: Arc<Rules>,
    users: HashMap<String, UserPolicy>,
}

/// The rules in force. A change applies to the very next permission check, and
/// an invalid one is refused without touching what is in force.
pub struct PolicyStore {
    state: RwLock<State>,
}

impl PolicyStore {
    pub fn new(global: Policy) -> Result<Self, PolicyError> {
        Ok(Self {
            state: RwLock::new(State {
                global: Rules::new(global)?,
                users: HashMap::new(),
            }),
        })
    }

    pub fn rules(&self, user: &str) -> Arc<Rules> {
        let state = self.state.read();
        match state.users.get(user) {
            Some(own) => own.rules.clone(),
            None => state.global.clone(),
        }
    }

    pub fn set_global(&self, policy: Policy) -> Result<(), PolicyError> {
        let mut state = self.state.write();
        let global = Rules::new(policy)?;
        let updated = state
            .users
            .iter()
            .map(|(user, own)| Ok((user.clone(), Rules::with_overrides(&global.policy, &own.overrides)?)))
            .collect::<Result<Vec<_>, PolicyError>>()?;
        for (user, rules) in updated {
            if let Some(own) = state.users.get_mut(&user) {
                own.rules = rules;
            }
        }
        state.global = global;
        Ok(())
    }

    /// Replaces a user's overrides. Keys are those of [`Policy`]; a list may
    /// also be `{"mode": "extend", "add": [], "remove": []}` or
    /// `{"mode": "replace", "values": []}`.
    pub fn set_user(&self, user: &str, overrides: Map<String, Value>) -> Result<(), PolicyError> {
        let mut state = self.state.write();
        if overrides.is_empty() {
            state.users.remove(user);
            return Ok(());
        }
        if state.users.len() >= MAX_POLICY_USERS && !state.users.contains_key(user) {
            return Err(PolicyError::TooManyUsers);
        }
        let rules = Rules::with_overrides(&state.global.policy, &overrides)?;
        state.users.insert(user.into(), UserPolicy { overrides, rules });
        Ok(())
    }
}
