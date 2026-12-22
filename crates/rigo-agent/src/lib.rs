//! AI sessions on the Copilot runtime.
//!
//! [`Engines`] keeps an [`Engine`] per project: one runtime process with its
//! sessions. A [`Session`] answers messages as a [`Turn`], a bounded stream of
//! [`Event`]s. What a session may touch is decided by its [`Sandbox`],
//! following a [`PolicyStore`].

pub mod engine;
pub mod engines;
pub mod guard;
pub mod limits;
pub mod policy;
pub mod sandbox;
mod turn;

pub use copilot_sdk::{
    Attachment, Error as SdkError, GetAuthStatusResponse, Model, Tool, ToolInvocation, ToolResult, ToolResultExpanded, tool,
};
pub use engine::{
    Engine, EngineConfig, Error, Mode, Provider, Session, SessionConfig, ToolProgress, Turn,
};
pub use engines::{EngineStatus, Engines, Lease};
pub use policy::{Policy, PolicyError, PolicyStore};
pub use sandbox::{AuditEntry, AuditSink, Decision, Denial, Sandbox};
pub use turn::Event;
