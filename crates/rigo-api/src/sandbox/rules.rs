//! Rules of the server and of workspaces. Those of a workspace can only make
//! things stricter.

use rigo_vault::SandboxProfile;
use serde_json::Value;

use crate::{App, http::Failure, params};

/// Those of the server.
#[derive(Default)]
pub struct System {
    /// Hosts that nothing may reach.
    pub never: Vec<String>,
    /// System calls that nothing may use.
    pub calls: Vec<String>,
    /// Hosts of one kind of program: the kind, what is done, and the host.
    hosts: Vec<(String, String, String)>,
}

impl System {
    pub async fn read(app: &App) -> Result<Self, Failure> {
        const QUERY: &str = "
            SELECT scope, rule_type, pattern, action FROM sandbox_system_rules
            WHERE enabled = true ORDER BY scope, rule_type, priority LIMIT 5000";
        let rows = app.db.all(QUERY, &[]).await?;
        let mut rules = Self::default();
        for row in &rows {
            let text = |name: &str| row[name].as_str().unwrap_or_default().to_owned();
            let (scope, pattern, action) = (text("scope"), text("pattern"), text("action"));
            match (scope.strip_prefix("profile:"), row["rule_type"].as_str()) {
                (Some(kind), Some("network")) => {
                    let action = if action == "allow" { action } else { "deny".into() };
                    rules.hosts.push((kind.to_owned(), action, pattern));
                }
                (None, Some("network")) if scope == "global" && action == "deny" => rules.never.push(pattern),
                (None, Some("syscall")) if scope == "global" && action == "deny" => rules.calls.push(pattern),
                _ => {}
            }
        }
        Ok(rules)
    }

    pub fn hosts(&self, key: &str, action: &str) -> Vec<String> {
        self.hosts.iter().filter(|(kind, does, _)| kind == key && does == action).map(|(_, _, host)| host.clone()).collect()
    }
}

/// Those of a workspace.
#[derive(Default)]
pub struct Own {
    /// The kinds of programs that it lets run; all when there are none.
    kinds: Vec<String>,
    /// Hosts that it does not want to be reached.
    denied: Vec<String>,
}

impl Own {
    pub async fn read(app: &App, workspace: &str) -> Result<Self, Failure> {
        const KINDS: &str = "SELECT allowed_profile_keys AS kinds FROM workspace_sandbox_settings WHERE workspace_id = $1";
        const DENIED: &str = "
            SELECT pattern FROM workspace_sandbox_rules
            WHERE workspace_id = $1 AND enabled = true AND rule_type = 'network' AND action = 'deny'
            ORDER BY priority LIMIT 5000";
        let id = params![workspace];
        let (settings, denied) = tokio::try_join!(app.db.one(KINDS, id), app.db.all(DENIED, id))?;
        let texts = |values: &Value| {
            values.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
        };
        Ok(Self {
            kinds: settings.map(|row| texts(&row["kinds"])).unwrap_or_default(),
            denied: denied.iter().filter_map(|row| row["pattern"].as_str()).map(str::to_owned).collect(),
        })
    }

    pub fn apply(&self, profile: &mut SandboxProfile, system: &System) -> Result<(), String> {
        if !self.kinds.is_empty() && !self.kinds.contains(&profile.id) {
            return Err(format!("Workspace policy prohibits profile {}", profile.id));
        }
        let network = &mut profile.network;
        network.allow.retain(|host| !self.denied.contains(host));
        for host in self.denied.iter().chain(&system.never) {
            if !network.deny.contains(host) {
                network.deny.push(host.clone());
            }
        }
        Ok(())
    }
}
