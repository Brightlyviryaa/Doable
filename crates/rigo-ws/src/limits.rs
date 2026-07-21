//! Every bound that keeps this process's memory flat, in one place.
//!
//! Rule for the whole crate: anything that can grow with traffic or time is
//! listed here, and has code that enforces it.

use std::time::Duration;

const KIB: usize = 1024;
const MIB: usize = 1024 * KIB;

/// Default for `WS_MAX_CONNECTIONS`.
pub const DEFAULT_MAX_CONNECTIONS: usize = 10_000;

/// Largest inbound WebSocket message.
pub const MAX_WS_MESSAGE: usize = 8 * MIB;
/// Largest body on the internal HTTP endpoints.
pub const MAX_HTTP_BODY: usize = 8 * MIB;

/// Per-connection send queue. A client that falls this far behind is
/// disconnected; the web client reconnects and resyncs.
pub const MAX_QUEUED_MESSAGES: usize = 512;
pub const MAX_QUEUED_BYTES: usize = 32 * MIB;
/// A single socket write may not take longer than this.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(20);

pub const MAX_FILES_PER_ROOM: usize = 512;
pub const MAX_FILE_BYTES: usize = 4 * MIB;
/// Encoded size at which a room's document stops accepting updates.
pub const MAX_DOC_BYTES: usize = 16 * MIB;
/// Updates parked because the ones they depend on have not arrived.
pub const MAX_PENDING_BYTES: usize = MIB;

pub const MAX_OPEN_FILES: usize = 128;
pub const MAX_PATH_BYTES: usize = 1024;
pub const MAX_CHAT_BYTES: usize = 64 * KIB;
/// Short enum-like strings sent by clients (view, status).
pub const MAX_LABEL_BYTES: usize = 64;

pub const PERSIST_INTERVAL: Duration = Duration::from_millis(500);
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(5);
/// Default for `WS_ROOM_GRACE_SECS`: how long an empty room waits for a
/// reconnecting user.
pub const ROOM_GRACE: Duration = Duration::from_secs(30);
/// An empty room whose files cannot be written is dropped after this long, so
/// that a full disk cannot turn into unbounded memory.
pub const ROOM_GIVE_UP: Duration = Duration::from_secs(600);

pub const PING_INTERVAL: Duration = Duration::from_secs(30);
/// No frame at all, not even a pong: the peer is gone.
pub const SILENCE_TIMEOUT: Duration = Duration::from_secs(90);
pub const IDLE_AFTER: Duration = Duration::from_secs(60);
pub const DISCONNECT_AFTER: Duration = Duration::from_secs(300);
pub const CURSOR_MIN_INTERVAL: Duration = Duration::from_millis(50);

pub const MAX_API_CALLS: usize = 64;
pub const API_TIMEOUT: Duration = Duration::from_secs(10);
pub const MAX_API_RESPONSE: usize = 4 * MIB;

pub const DB_CONNECTIONS: usize = 4;
pub const DB_TIMEOUT: Duration = Duration::from_secs(5);

pub const MAX_QUEUED_SPANS: usize = 2048;
pub const SPAN_BATCH: usize = 256;
pub const SPAN_FLUSH_INTERVAL: Duration = Duration::from_secs(5);
