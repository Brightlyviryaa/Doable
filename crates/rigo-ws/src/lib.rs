//! Real-time collaboration server: presence, chat, visual editing and shared
//! documents, over one WebSocket per browser tab.
//!
//! Ported from `services/ws` in Doable (MIT, (c) 2026 Doable Works LLC).
//! Bounds on memory are listed in [`limits`].

pub mod api;
pub mod auth;
pub mod connection;
pub mod db;
pub mod document;
pub mod http;
pub mod limits;
pub mod outbound;
pub mod protocol;
pub mod registry;
pub mod room;
pub mod secrets;
pub mod spans;
pub mod storage;

use std::sync::Arc;

use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

pub struct App {
    pub rooms: registry::Registry,
    pub api: api::Api,
    pub db: Option<deadpool_postgres::Pool>,
    pub tokens: auth::Tokens,
    pub internal_secret: String,
    pub allowed_origins: Vec<String>,
    pub production: bool,
    pub tracer: spans::Tracer,
    /// One permit per connection.
    pub slots: Arc<Semaphore>,
    pub max_connections: usize,
    pub shutdown: CancellationToken,
}
