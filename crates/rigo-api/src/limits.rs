//! Every bound on what this service holds in memory.

use std::time::Duration;

/// A request body that is read here. Bodies for Node are streamed.
pub const MAX_BODY: usize = 1024 * 1024;
/// For skills and their files, of up to 2 million characters.
pub const MAX_SKILL_BODY: usize = 8 * 1024 * 1024;
/// For a query, including the wait for a connection.
pub const QUERY_TIMEOUT: Duration = Duration::from_secs(30);

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Node closes idle connections after 5 seconds; stop using them before that.
pub const NODE_IDLE: Duration = Duration::from_secs(4);
pub const NODE_IDLE_CONNECTIONS: usize = 64;
/// How long Node and open requests get to finish.
pub const STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// Messages on their way to the WebSocket server. Later ones are dropped.
pub const MAX_BROADCASTS: usize = 64;
pub const BROADCAST_TIMEOUT: Duration = Duration::from_secs(5);

/// Clients the rate limiter remembers at once.
pub const MAX_RATE_KEYS: usize = 50_000;

/// For an answer of Stripe.
pub const PAYMENT_TIMEOUT: Duration = Duration::from_secs(30);
/// For a service with AI models to list them.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(5);
pub const MAX_MODELS_BODY: usize = 8 * 1024 * 1024;
pub const MAX_MODELS: usize = 5_000;
/// For finding a domain.
pub const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);
/// For Caddy to read its configuration again.
pub const RELOAD_TIMEOUT: Duration = Duration::from_secs(10);

/// A bundle of the marketplace, packed and unpacked.
pub const MAX_BUNDLE: usize = 16 * 1024 * 1024;
/// The files in a zip, also those that are not looked at.
pub const MAX_BUNDLE_FILES: usize = 20_000;
/// A repository on GitHub, as a zip.
pub const MAX_REPOSITORY: usize = 64 * 1024 * 1024;
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);
/// Zips that are read at once. Others wait.
pub const MAX_IMPORTS: usize = 2;

/// Files of a project that are copied for a remix. Larger ones are left out.
pub const MAX_REMIX_FILE: u64 = 1024 * 1024;
pub const MAX_REMIX_FILES: usize = 10_000;
pub const MAX_REMIX: usize = 256 * 1024 * 1024;
pub const REMIX_TIMEOUT: Duration = Duration::from_secs(120);
