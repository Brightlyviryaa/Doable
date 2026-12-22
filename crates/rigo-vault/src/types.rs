use std::{path::PathBuf, sync::Arc, time::Duration};

use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::Tracer;

pub type AuditSink = Arc<dyn Fn(AuditEntry) + Send + Sync>;

#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("Unknown frameworkId \"{0}\". Known: {1}")]
    UnknownFramework(String, String),
    #[error("{0}")]
    BackendUnavailable(String),
    #[error("invalid sandbox profile: {0}")]
    InvalidProfile(String),
    #[error("[{layer}] {message}")]
    Layer {
        layer: &'static str,
        message: String,
    },
}

/// Limits as systemd spells them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceLimits {
    /// `"150M"`, `"1G"`.
    pub memory_max: String,
    /// `"50%"`.
    pub cpu_quota: String,
    /// Most processes and threads.
    pub tasks_max: u32,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            memory_max: "200M".into(),
            cpu_quota: "50%".into(),
            tasks_max: 64,
        }
    }
}

impl ResourceLimits {
    /// Megabytes in `memory_max`; 200 when it cannot be read.
    pub fn memory_mb(&self) -> u64 {
        const FALLBACK: u64 = 200;
        let value = self.memory_max.trim_end();
        let digits = value.trim_end_matches(|c: char| c.is_ascii_alphabetic());
        let unit = value[digits.len()..].to_ascii_uppercase();
        let Ok(number) = digits.trim_end().parse::<u64>() else {
            return FALLBACK;
        };
        match unit.as_str() {
            "" | "M" => number,
            "G" => number.saturating_mul(1024),
            "K" => ((number + 512) / 1024).max(1),
            _ => FALLBACK,
        }
    }

    /// Whole percent in `cpu_quota`; 50 when it cannot be read.
    pub fn cpu_percent(&self) -> u32 {
        self.cpu_quota.trim_end_matches('%').parse().unwrap_or(50)
    }
}

/// A command after a backend has wrapped it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct WrappedCommand {
    pub command: String,
    pub args: Vec<String>,
    /// Added on top of the caller's environment.
    pub env: IndexMap<String, String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StdioMode {
    #[default]
    Pipe,
    /// Also its input, which is closed otherwise.
    Both,
    Inherit,
    Ignore,
}

#[derive(Clone, Default)]
pub struct VaultOptions {
    /// `false` skips the Node.js permission model.
    pub permission_model: Option<bool>,
    pub resource_limits: Option<ResourceLimits>,
    /// Backend name, or `None`/`"auto"` for the best one available.
    pub backend: Option<String>,
    /// Safe config templates that replace or extend the built-in ones.
    pub templates: IndexMap<String, String>,
    pub locked_files: Vec<String>,
    pub read_only_paths: Vec<PathBuf>,
    pub on_audit: Option<AuditSink>,
    pub tracer: Tracer,
}

#[derive(Clone, Debug)]
pub struct SpawnOptions {
    pub cwd: PathBuf,
    /// Confine the process to this directory with the Node.js permission model.
    pub jail: Option<PathBuf>,
    pub read_only_paths: Vec<PathBuf>,
    pub lock_configs: bool,
    pub block_child_process: bool,
    pub block_outbound_net: bool,
    /// The child's whole environment; nothing is inherited.
    pub env: IndexMap<String, String>,
    pub resource_limits: Option<ResourceLimits>,
    pub stdio: StdioMode,
}

impl SpawnOptions {
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            jail: None,
            read_only_paths: Vec::new(),
            lock_configs: true,
            block_child_process: true,
            block_outbound_net: true,
            env: IndexMap::new(),
            resource_limits: None,
            stdio: StdioMode::Pipe,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ExecOptions {
    pub cwd: PathBuf,
    /// The only directory the command may write to.
    pub jail: PathBuf,
    pub env: IndexMap<String, String>,
    pub timeout: Duration,
    pub resource_limits: Option<ResourceLimits>,
    pub block_network: bool,
}

impl ExecOptions {
    pub fn new(jail: impl Into<PathBuf>) -> Self {
        let jail = jail.into();
        Self {
            cwd: jail.clone(),
            jail,
            env: IndexMap::new(),
            timeout: Duration::from_secs(30),
            resource_limits: None,
            block_network: true,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecResult {
    /// `None` when a signal ended the command.
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    /// We killed it: it ran too long or wrote too much.
    pub killed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signal: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditKind {
    ConfigLock,
    Spawn,
    PermissionJail,
    ResourceLimit,
}

#[derive(Clone, Debug, Serialize)]
pub struct AuditEntry {
    /// RFC 3339, in UTC.
    pub timestamp: String,
    pub kind: AuditKind,
    pub details: Map<String, Value>,
}

/// Sends an audit entry when someone listens.
pub(crate) fn audit(sink: Option<&AuditSink>, kind: AuditKind, details: Value) {
    if let Some(sink) = sink {
        sink(AuditEntry {
            timestamp: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            kind,
            details: object(details),
        });
    }
}

pub(crate) fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}
