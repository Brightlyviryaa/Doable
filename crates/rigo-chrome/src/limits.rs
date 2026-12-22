//! Every bound this crate enforces, in one place.

use std::time::Duration;

/// One message from Chrome; the largest is a finished PDF in base64.
pub const MAX_CHROME_MESSAGE: usize = 128 * 1024 * 1024;
pub const CHROME_START: Duration = Duration::from_secs(30);
/// Loading a document, with its fonts and images.
pub const LOAD_TIMEOUT: Duration = Duration::from_secs(30);
/// Opening a page of a server.
pub const OPEN_TIMEOUT: Duration = Duration::from_secs(15);
/// Chrome is stopped when unused for this long.
pub const CHROME_IDLE: Duration = Duration::from_secs(3 * 60);
/// What Chrome gets to end by itself.
pub const CHROME_STOP: Duration = Duration::from_secs(5);
