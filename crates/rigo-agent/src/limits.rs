//! Every bound this crate enforces, in one place.

use std::time::Duration;

/// Users with their own policy overrides.
pub const MAX_POLICY_USERS: usize = 100_000;
/// Highest per-minute rate a policy may allow; also bounds the rate limiter.
pub const MAX_RATE_PER_MINUTE: u32 = 10_000;

/// Sessions one engine keeps open. The least recently used idle one is closed
/// to make room; its history stays on disk and can be resumed.
pub const MAX_SESSIONS: usize = 32;
/// Engines, each with its own runtime process, open at once.
pub const MAX_ENGINES: usize = 20;
/// An engine nobody has used for this long is stopped.
pub const ENGINE_IDLE: Duration = Duration::from_secs(5 * 60);
/// Engines are replaced after this long, before their tokens go stale.
pub const ENGINE_MAX_AGE: Duration = Duration::from_secs(60 * 60);
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(60);

pub const START_TIMEOUT: Duration = Duration::from_secs(60);
pub const STOP_TIMEOUT: Duration = Duration::from_secs(25);
/// Any single request to the runtime.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the runtime may take to accept a message.
pub const SEND_TIMEOUT: Duration = Duration::from_secs(15);

/// Tool arguments are searched for forbidden code up to this many bytes.
pub const MAX_SCANNED_ARGS: usize = 4 * 1024 * 1024;

/// Events a turn's reader may fall behind by before the turn is stopped.
pub const MAX_QUEUED_EVENTS: usize = 16 * 1024;
pub const MAX_QUEUED_BYTES: usize = 32 * 1024 * 1024;

/// Silence allowed before the model starts to answer.
pub const FIRST_EVENT: Duration = Duration::from_secs(120);
/// Silence allowed after that. Writing a large file can take minutes without
/// a single event.
pub const NEXT_EVENT: Duration = Duration::from_secs(5 * 60);
/// Silence allowed while a tool runs.
pub const TOOL_EVENT: Duration = Duration::from_secs(10 * 60);
