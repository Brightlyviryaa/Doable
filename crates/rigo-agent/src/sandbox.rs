//! Decides each permission request the runtime makes before it touches a file,
//! a command, a URL or a tool.

use std::{
    collections::VecDeque,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{Value, json};

use crate::policy::{PolicyStore, Rules};

const NETWORK_COMMANDS: [&str; 12] = [
    "curl", "wget", "nc", "ncat", "netcat", "socat", "ssh", "scp", "sftp", "rsync", "telnet", "ftp",
];

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Denial {
    /// For the audit log.
    pub reason: String,
    /// For the AI.
    pub feedback: String,
}

pub type Decision = Result<(), Denial>;

fn deny(reason: impl Into<String>, feedback: impl Into<String>) -> Decision {
    Err(Denial {
        reason: reason.into(),
        feedback: feedback.into(),
    })
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditEntry {
    pub user_id: String,
    pub timestamp: String,
    pub kind: String,
    pub decision: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub details: Value,
}

pub type AuditSink = Arc<dyn Fn(AuditEntry) + Send + Sync>;

/// A sliding one-minute window. It never holds more entries than its limit.
#[derive(Default)]
struct RateLimit(Mutex<VecDeque<Instant>>);

impl RateLimit {
    fn allow(&self, per_minute: u32) -> bool {
        const WINDOW: Duration = Duration::from_secs(60);
        let now = Instant::now();
        let mut recent = self.0.lock();
        while recent
            .front()
            .is_some_and(|at| now.duration_since(*at) > WINDOW)
        {
            recent.pop_front();
        }
        if recent.len() >= per_minute as usize {
            return false;
        }
        recent.push_back(now);
        true
    }
}

/// One user's access to one project.
pub struct Sandbox {
    user: String,
    root: PathBuf,
    /// The root with links resolved, for comparing against real paths.
    real_root: PathBuf,
    policies: Arc<PolicyStore>,
    audit: Option<AuditSink>,
    commands: RateLimit,
    writes: RateLimit,
}

impl Sandbox {
    pub fn new(
        user: impl Into<String>,
        root: &Path,
        policies: Arc<PolicyStore>,
        audit: Option<AuditSink>,
    ) -> Self {
        let root = normalize(root);
        Self {
            user: user.into(),
            real_root: real_path(&root),
            root,
            policies,
            audit,
            commands: RateLimit::default(),
            writes: RateLimit::default(),
        }
    }

    pub fn check(&self, request: &Value) -> Decision {
        let kind = text(request, "kind");
        let rules = self.policies.rules(&self.user);
        let decision = if rules.policy.suspended {
            deny("user suspended", "Your account is suspended.")
        } else if request.get("requestSandboxBypass") == Some(&Value::Bool(true)) {
            deny(
                "sandbox bypass requested",
                "Leaving the sandbox is not allowed.",
            )
        } else {
            match kind {
                "write" => self.write(&rules, request),
                "read" => self.read(&rules, request),
                "shell" => self.shell(&rules, request),
                "url" => url(&rules, text(request, "url")),
                "mcp" => mcp(&rules, request),
                "custom-tool" => custom_tool(&rules, text(request, "toolName")),
                _ => deny(
                    "unknown permission kind",
                    "Permission denied: unknown request type.",
                ),
            }
        };
        if let Some(audit) = &self.audit
            && rules.policy.audit_permissions
        {
            audit(AuditEntry {
                user_id: self.user.clone(),
                timestamp: chrono::Utc::now()
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                kind: if kind.is_empty() { "unknown" } else { kind }.into(),
                decision: if decision.is_ok() { "approved" } else { "denied" },
                reason: decision.as_ref().err().map(|denial| denial.reason.clone()),
                details: details(kind, request),
            });
        }
        decision
    }

    fn write(&self, rules: &Rules, request: &Value) -> Decision {
        if text(request, "fileName").is_empty() {
            return deny("no fileName", "Write blocked: no file path specified.");
        }
        // One request may cover several files, or a move from one to another.
        let edits = request
            .get("fileEdits")
            .and_then(Value::as_array)
            .into_iter()
            .flatten();
        let after: Vec<_> = edits.clone().filter_map(|edit| edit.get("after")).collect();
        let before = edits.filter_map(|edit| edit.get("before"));
        let paths = [text(request, "fileName"), text(request, "resolvedPath")]
            .into_iter()
            .chain(after.iter().copied().chain(before).map(|file| text(file, "path")))
            .filter(|path| !path.is_empty());
        for path in paths {
            if !self.contains(path) {
                return deny(
                    "outside sandbox",
                    "Write blocked: path is outside your project directory.",
                );
            }
            if let Err(reason) = extension_allowed(rules, path) {
                let feedback = format!("Write blocked: {reason}.");
                return deny(reason, feedback);
            }
        }
        let max = rules.policy.max_write_bytes;
        let sizes = after
            .iter()
            .map(|file| text(file, "content"))
            .chain([text(request, "newFileContents")])
            .map(|content| content.len() as u64);
        if max > 0 && sizes.max() > Some(max) {
            return deny("file too large", "Write blocked: file exceeds size limit.");
        }
        if !self.writes.allow(rules.policy.writes_per_minute) {
            return deny(
                "rate limit exceeded",
                "Write blocked: rate limit exceeded. Try again shortly.",
            );
        }
        Ok(())
    }

    fn read(&self, rules: &Rules, request: &Value) -> Decision {
        let path = text(request, "path");
        if path.is_empty() {
            return deny("no path", "Read blocked: no path specified.");
        }
        let resolved = text(request, "resolvedPath");
        if !self.readable(rules, path) || !resolved.is_empty() && !self.readable(rules, resolved) {
            return deny(
                "outside sandbox",
                "Read blocked: path is outside your allowed directories.",
            );
        }
        Ok(())
    }

    fn shell(&self, rules: &Rules, request: &Value) -> Decision {
        let policy = &rules.policy;
        if policy.commands_block_all {
            return deny("all shell blocked", "Shell commands are disabled.");
        }
        let full = text(request, "fullCommandText");
        let commands: Vec<String> = request
            .get("commands")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|command| text(command, "identifier").to_lowercase())
            .collect();
        if commands.is_empty() {
            return deny(
                "unrecognized command",
                "Command blocked: it could not be analyzed.",
            );
        }
        let listed = |list: &[String], id: &str, name: &str| {
            list.iter()
                .any(|item| item.eq_ignore_ascii_case(id) || item.eq_ignore_ascii_case(name))
        };
        for id in &commands {
            let name = command_name(id);
            if listed(&policy.commands_blocked, id, name) {
                return deny(
                    format!("blocked command: {id}"),
                    format!("Command \"{name}\" is not allowed."),
                );
            }
            if !listed(&policy.commands_allowed, id, name) {
                return deny(
                    format!("unknown command: {id}"),
                    format!("Command \"{name}\" is not in the allowed list."),
                );
            }
        }
        if policy.commands_block_network {
            for id in &commands {
                let name = command_name(id);
                if NETWORK_COMMANDS.contains(&name) {
                    return deny(
                        format!("network command: {id}"),
                        format!("Network command \"{name}\" is not allowed."),
                    );
                }
            }
        }
        // The project's own path would otherwise match patterns like /home/.
        let command = full.replace(&*self.root.to_string_lossy(), "<sandbox>");
        for (pattern, source) in rules.traversal.iter().zip(&policy.traversal_patterns) {
            if pattern.is_match(&command) {
                return deny(
                    format!("path traversal pattern: {source}"),
                    "Command blocked: contains suspicious path patterns.",
                );
            }
        }
        for path in strings(request.get("possiblePaths")) {
            if !self.readable(rules, path) {
                return deny(
                    format!("path outside sandbox: {path}"),
                    "Command blocked: references path outside your project.",
                );
            }
        }
        if !self.commands.allow(policy.commands_per_minute) {
            return deny(
                "rate limit exceeded",
                "Command blocked: rate limit exceeded. Try again shortly.",
            );
        }
        Ok(())
    }

    fn contains(&self, path: &str) -> bool {
        inside(path, &self.root, &self.real_root)
    }

    fn readable(&self, rules: &Rules, path: &str) -> bool {
        self.contains(path)
            || rules.policy.read_only_roots.iter().any(|root| {
                let root = normalize(Path::new(root));
                let real_root = real_path(&root);
                inside(path, &root, &real_root)
                    // A link in the project may point at a shared package.
                    || lexically_inside(Path::new(path), &self.root, &self.real_root)
                        && real_path(Path::new(path)).starts_with(&real_root)
            })
    }
}

/// Relative paths count as outside: a command may have changed directory.
/// Links are followed, so one inside the project cannot lead out of it.
fn inside(path: &str, root: &Path, real_root: &Path) -> bool {
    let path = Path::new(path);
    lexically_inside(path, root, real_root) && real_path(path).starts_with(real_root)
}

fn lexically_inside(path: &Path, root: &Path, real_root: &Path) -> bool {
    let normal = normalize(path);
    path.is_absolute() && (normal.starts_with(root) || normal.starts_with(real_root))
}

/// Resolves `.` and `..` without looking at the disk.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

/// Follows links in the part of the path that exists. A dangling link gives an
/// empty path, which is inside nothing.
fn real_path(path: &Path) -> PathBuf {
    for ancestor in path.ancestors() {
        if let Ok(real) = ancestor.canonicalize() {
            return match path.strip_prefix(ancestor) {
                Ok(rest) => normalize(&real.join(rest)),
                Err(_) => PathBuf::new(),
            };
        }
        if ancestor.is_symlink() {
            break;
        }
    }
    PathBuf::new()
}

fn extension_allowed(rules: &Rules, path: &str) -> Result<(), String> {
    let Some(extension) = Path::new(path).extension() else {
        return Ok(());
    };
    let extension = format!(".{}", extension.to_string_lossy().to_lowercase());
    let listed = |list: &Option<Vec<String>>| list.as_ref().map(|list| list.contains(&extension));
    if listed(&rules.policy.blocked_extensions) == Some(true) {
        return Err(format!("file extension {extension} is blocked"));
    }
    if listed(&rules.policy.allowed_extensions) == Some(false) {
        return Err(format!(
            "file extension {extension} is not in the allowed list"
        ));
    }
    Ok(())
}

fn url(rules: &Rules, url: &str) -> Decision {
    if rules.policy.urls_block_all {
        return deny("all URLs blocked", "URL access is disabled.");
    }
    if rules.url_deny.iter().any(|pattern| pattern.is_match(url)) {
        return deny(
            "url in denylist",
            "URL access blocked: this URL is explicitly denied.",
        );
    }
    if !rules.url_allow.iter().any(|pattern| pattern.is_match(url)) {
        return deny(
            "url not in allowlist",
            "URL access blocked: only localhost and common CDNs are allowed.",
        );
    }
    Ok(())
}

fn mcp(rules: &Rules, request: &Value) -> Decision {
    let policy = &rules.policy;
    if !policy.mcp_enabled {
        return deny(
            "mcp blocked in sandbox",
            "MCP tools are disabled in sandbox mode.",
        );
    }
    let server = text(request, "serverName");
    let tool = text(request, "toolName");
    let full = format!("{server}/{tool}");
    let has = |list: &[String], item: &str| list.iter().any(|entry| entry == item);
    if !policy.mcp_allowed_servers.is_empty() && !has(&policy.mcp_allowed_servers, server) {
        return deny(
            format!("server not allowed: {server}"),
            format!("MCP server \"{server}\" is not in the allowed list."),
        );
    }
    if has(&policy.mcp_blocked_tools, tool) || has(&policy.mcp_blocked_tools, &full) {
        return deny(
            format!("tool blocked: {full}"),
            format!("MCP tool \"{tool}\" is blocked."),
        );
    }
    Ok(())
}

fn custom_tool(rules: &Rules, tool: &str) -> Decision {
    let policy = &rules.policy;
    if !policy.custom_tools_enabled {
        return deny(
            "custom tools blocked in sandbox",
            "Custom tools are disabled in sandbox mode.",
        );
    }
    let allowed = &policy.custom_tools_allowed;
    if !allowed.is_empty() && !allowed.iter().any(|entry| entry == tool) {
        return deny(
            format!("tool not allowed: {tool}"),
            format!("Custom tool \"{tool}\" is not in the allowed list."),
        );
    }
    Ok(())
}

/// The runtime sends the whole command as the identifier: `/usr/bin/npm install x`.
fn command_name(id: &str) -> &str {
    let first = id.split_whitespace().next().unwrap_or_default();
    first.rsplit(['/', '\\']).next().unwrap_or(first)
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn strings(value: Option<&Value>) -> impl Iterator<Item = &str> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

/// What the log keeps: names, never file contents.
fn details(kind: &str, request: &Value) -> Value {
    match kind {
        "write" => json!({ "fileName": text(request, "fileName") }),
        "read" => json!({ "filePath": text(request, "path") }),
        "shell" => json!({ "fullCommand": text(request, "fullCommandText") }),
        "url" => json!({ "url": text(request, "url") }),
        "mcp" => json!({
            "serverName": text(request, "serverName"),
            "toolName": text(request, "toolName"),
        }),
        "custom-tool" => json!({ "toolName": text(request, "toolName") }),
        _ => json!({}),
    }
}
