//! Pictures of previews, and what is wrong with them that only a browser sees.

use std::{
    sync::LazyLock,
    time::{Duration, Instant},
};

use regex::Regex;
use rigo_chrome::{Browsers, can_be_apart};
use tokio::{fs, time::sleep};
use uuid::Uuid;

use crate::{
    App,
    limits::{MAX_BROWSERS, PICTURE_TIMEOUT},
    params,
};

const SCREEN: (u32, u32) = (1280, 720);
const WORKS: &str = include_str!("works.js");
const BROKEN: &str = include_str!("broken.js");
const BLANK: &str = "The app rendered a BLANK screen: React mounted but #root has 0 children and \
    the page is empty, with no Vite error overlay. This is a runtime error thrown \
    during render/mount (check the browser console). Read src/main.tsx and src/App.tsx, \
    find the throw (a bad hook call, undefined access, or a crashing top-level component), \
    and fix it so the app renders.";

/// The socket for changes cannot always be reached. The app works without it.
static SOCKET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)failed to connect to websocket|\[vite\][^\n]*websocket|server connection lost|websocket connection[^\n]*fail")
        .expect("a constant")
});

pub struct Pictures {
    browsers: Browsers,
}

impl Default for Pictures {
    fn default() -> Self {
        Self { browsers: Browsers::new(MAX_BROWSERS) }
    }
}

/// How often to try, and who wants it: `auto`, `admin` or `regenerate`.
#[derive(Clone, Copy)]
pub struct How {
    pub times: u32,
    pub pause: Duration,
    pub by: &'static str,
}

/// An error that a page shows.
pub struct Seen {
    pub overlay: bool,
    pub message: String,
}

impl Pictures {
    pub async fn stop(&self) {
        self.browsers.stop().await;
    }

    /// Nothing if the page does not show the app.
    async fn picture(&self, url: &str) -> Result<Option<Vec<u8>>, String> {
        self.browsers.with(can_be_apart(), PICTURE_TIMEOUT, async |chrome| {
            let tab = chrome.open().await?;
            chrome.visit(&tab, url, SCREEN).await?;
            // For what moves when a page appears.
            sleep(Duration::from_secs(1)).await;
            let works = chrome.ask(&tab, WORKS).await? == true;
            let picture = if works { Some(chrome.picture(&tab).await?) } else { None };
            chrome.close(tab).await?;
            Ok(picture)
        }).await
    }

    /// Finds what is wrong with a page. Nothing is, if there is no browser.
    pub async fn broken(&self, url: &str) -> Option<Seen> {
        let look = self.browsers.with(can_be_apart(), PICTURE_TIMEOUT, async |chrome| {
            let tab = chrome.open().await?;
            chrome.visit(&tab, url, SCREEN).await?;
            sleep(Duration::from_millis(1200)).await;
            let seen = chrome.ask(&tab, BROKEN).await?;
            chrome.close(tab).await?;
            Ok(seen)
        });
        let seen = look.await.inspect_err(|error| tracing::debug!("cannot look at {url}: {error}")).ok()?;
        match seen["kind"].as_str()? {
            "overlay" => {
                let message: String = seen["message"].as_str()?.chars().take(800).collect();
                (!SOCKET.is_match(&message)).then_some(Seen { overlay: true, message })
            }
            _ => Some(Seen { overlay: false, message: BLANK.into() }),
        }
    }
}

/// Written beside it first: someone may just be reading the old one.
async fn save(app: &App, project: Uuid, picture: &[u8]) -> std::io::Result<()> {
    fs::create_dir_all(&app.thumbnails).await?;
    let part = app.thumbnails.join(format!(".{project}-{}", Uuid::new_v4().simple()));
    let saved = async {
        fs::write(&part, picture).await?;
        fs::rename(&part, app.thumbnails.join(format!("{project}.png"))).await
    };
    let saved = saved.await;
    if saved.is_err() {
        let _ = fs::remove_file(&part).await;
    }
    saved
}

/// Takes the picture of a project, and writes down how that went. Whether it did.
pub async fn take(app: &App, project: Uuid, url: &str, how: How) -> bool {
    let start = Instant::now();
    let mut left = how.times;
    let (status, why) = loop {
        let why = match app.pictures.picture(url).await {
            Ok(Some(picture)) => match save(app, project, &picture).await {
                Ok(()) => break ("success", None),
                Err(error) => ("failed", error.to_string()),
            },
            Ok(None) => ("skipped", format!("Preview has errors after {} attempts", how.times)),
            Err(error) => ("failed", error),
        };
        left = left.saturating_sub(1);
        if left == 0 {
            tracing::warn!("no picture of project {project}: {}", why.1);
            break (why.0, Some(why.1));
        }
        sleep(how.pause).await;
    };
    const DONE: &str = "
        INSERT INTO thumbnail_logs (project_id, status, preview_url, error_message, duration_ms, triggered_by)
        VALUES ($1, $2, $3, $4, $5, $6)";
    let took = i32::try_from(start.elapsed().as_millis()).unwrap_or(i32::MAX);
    if let Err(error) = app.db.all(DONE, params![project, status, url, why, took, how.by]).await {
        tracing::warn!("the attempt at a picture of project {project} was not written down: {error:#}");
    }
    status == "success"
}

/// Forgets the picture of a deleted project.
pub async fn forget(app: &App, project: Uuid) {
    let _ = fs::remove_file(app.thumbnails.join(format!("{project}.png"))).await;
}
