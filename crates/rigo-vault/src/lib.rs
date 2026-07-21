//! Runtime jail for untrusted project processes: dev servers, builds and AI
//! shell commands. Port of `packages/dovault`.
//!
//! Two ways in:
//!
//! * [`Vault`] wraps a command in up to three layers: config lockdown, the
//!   Node.js permission model, and OS resource limits.
//! * [`sandbox::Sandboxes`] turns a declarative [`SandboxProfile`] into a spawn
//!   plan for the best sandbox on this host.
//!
//! Both start children through [`process`], which owns the whole process group:
//! dropping a handle kills everything the child started and removes its files.

pub mod config_guard;
pub mod host;
pub mod node_jail;
pub mod process;
pub mod profile;
pub mod resource;
pub mod sandbox;
pub mod tracer;
mod types;
mod vault;

pub use config_guard::ConfigGuard;
pub use host::{Host, Os};
pub use process::JailedProcess;
pub use profile::{SandboxProfile, compile_overrides, default_profile};
pub use resource::ResourceBackend;
pub use tracer::{Span, SpanHandle, SpanStatus, Tracer};
pub use types::{
    AuditEntry, AuditKind, AuditSink, ExecOptions, ExecResult, ResourceLimits, SpawnOptions,
    StdioMode, VaultError, VaultOptions, WrappedCommand,
};
pub use vault::Vault;
