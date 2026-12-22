use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use tokio::{
    sync::Semaphore,
    time::{sleep, timeout},
};

use crate::{Chrome, limits::CHROME_IDLE};

pub const TOO_LATE: &str = "Chrome took too long";

#[derive(Default)]
struct Free {
    kept: Vec<(Chrome, Instant)>,
    /// Someone looks after those that are kept.
    watched: bool,
}

/// A few of them, each for one work at a time. They are kept for the next until
/// they have been idle for a while.
pub struct Browsers {
    places: Semaphore,
    free: Arc<Mutex<Free>>,
}

impl Browsers {
    pub fn new(most: usize) -> Self {
        Self { places: Semaphore::new(most), free: Arc::default() }
    }

    /// Does something with one. `limit` does not count waiting for a free one.
    pub async fn with<T>(
        &self, apart: bool, limit: Duration, work: impl AsyncFnOnce(&mut Chrome) -> Result<T, String>,
    ) -> Result<T, String> {
        let _place = self.places.acquire().await.map_err(|error| error.to_string())?;
        // Taken out, so that a failed or cancelled one is not used again.
        let kept = self.free.lock().kept.pop();
        let mut chrome = match kept {
            Some((chrome, _)) => chrome,
            None => Chrome::start(apart).await?,
        };
        match timeout(limit, work(&mut chrome)).await.unwrap_or_else(|_| Err(TOO_LATE.into())) {
            Ok(done) => {
                self.keep(chrome);
                Ok(done)
            }
            Err(error) => {
                chrome.stop().await;
                Err(error)
            }
        }
    }

    fn keep(&self, chrome: Chrome) {
        let mut free = self.free.lock();
        free.kept.push((chrome, Instant::now()));
        if free.watched {
            return;
        }
        free.watched = true;
        let free = Arc::clone(&self.free);
        tokio::spawn(async move {
            loop {
                sleep(CHROME_IDLE / 6).await;
                let (idle, ends) = {
                    let mut free = free.lock();
                    let idle: Vec<_> = free.kept.extract_if(.., |(_, since)| since.elapsed() >= CHROME_IDLE).collect();
                    free.watched = !free.kept.is_empty();
                    (idle, !free.watched)
                };
                for (chrome, _) in idle {
                    chrome.stop().await;
                }
                if ends {
                    break;
                }
            }
        });
    }

    /// Ends those that nobody uses.
    pub async fn stop(&self) {
        let kept = std::mem::take(&mut self.free.lock().kept);
        for (chrome, _) in kept {
            chrome.stop().await;
        }
    }
}
