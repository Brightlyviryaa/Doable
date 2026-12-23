//! Every bound this crate enforces, in one place.

use std::time::Duration;

/// People it remembers. One who has nothing going on makes room for another.
pub const MAX_PEOPLE: usize = 500;
/// Google may want them to sign in again after this. Then they are forgotten.
pub const COOKIES_AGE: Duration = Duration::from_secs(60 * 60);
/// The cookies of one person that are of use.
pub const MAX_COOKIES: usize = 256 * 1024;
/// One request, with all that a browser sends.
pub const MAX_REQUEST: usize = 2 * 1024 * 1024;
pub const MAX_TOKEN: usize = 200;
pub const MAX_URL: usize = 2048;
pub const MAX_QUESTION: usize = 32 * 1024;
/// Sources of one person whose notebook is remembered.
pub const MAX_KNOWN: usize = 100;

/// Tools at work at once.
pub const MAX_CALLS: usize = 64;
/// Browsers that wait to hear that someone has to sign in.
pub const MAX_LISTENERS: usize = 512;
pub const KEEP_ALIVE: Duration = Duration::from_secs(30);

/// Chromes, each with the page of one person.
pub const MAX_CHROMES: usize = 5;
/// Waiting for one of them.
pub const CHROME_WAIT: Duration = Duration::from_secs(60);
/// One question to Google.
pub const GOOGLE_TIMEOUT: Duration = Duration::from_secs(120);
/// An answer of Google, in characters.
pub const MAX_ANSWER: usize = 16 * 1024 * 1024;
/// Brackets without an end in an answer.
pub const MAX_BROKEN: usize = 64;

/// How long a tool waits for a text. Some proxies give up after a minute.
pub const TEXT_TIMEOUT: Duration = Duration::from_secs(40);

/// Infographics being made at once.
pub const MAX_WORKING: usize = 20;
/// All that are remembered.
pub const MAX_JOBS: usize = 200;
/// A finished one is remembered for this long.
pub const JOB_AGE: Duration = Duration::from_secs(10 * 60);
/// `generate_infographic` answers after this at the latest.
pub const JOB_WAIT: Duration = Duration::from_secs(10);
/// Between two answers about the same one. Models ask again at once.
pub const POLL_GAP: Duration = Duration::from_secs(10);
/// For someone to sign in again while one is being made.
pub const SIGN_IN_WAIT: Duration = Duration::from_secs(120);
/// Looks at Google for a picture: about 15 minutes, but only two when it did not
/// even begin.
pub const MAX_LOOKS: usize = 90;
pub const MAX_LOOKS_FOR_NOTHING: usize = 12;

/// A finished picture on the disk.
pub const PICTURE_AGE: Duration = Duration::from_secs(24 * 60 * 60);
pub const MAX_PICTURES: usize = 200;
/// What a picture takes in memory while it is made smaller.
pub const MAX_PIXELS_MEMORY: u64 = 256 * 1024 * 1024;
pub const MAX_SIDE: u32 = 16_384;
/// The width of what comes out.
pub const WIDTH: u32 = 1024;

pub const SWEEP: Duration = Duration::from_secs(60);
