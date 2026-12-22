//! Every bound this crate enforces, in one place.

use std::time::Duration;

/// One request, which carries a whole document.
pub const MAX_REQUEST: usize = 32 * 1024 * 1024;
/// Requests worked on at once. No more are read until one is done.
pub const MAX_CALLS: usize = 4;
/// Data rows over all sheets of a workbook.
pub const MAX_ROWS: usize = 200_000;
/// Slides in a presentation.
pub const MAX_SLIDES: usize = 200;
/// An answer from the image service.
pub const MAX_IMAGE: usize = 32 * 1024 * 1024;
pub const IMAGE_TIMEOUT: Duration = Duration::from_secs(110);

/// A whole PDF, loading included.
pub const RENDER_TIMEOUT: Duration = Duration::from_secs(45);
