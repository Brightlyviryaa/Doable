//! A headless Chrome, driven over a pair of pipes. Unlike a debugging port,
//! those cannot be reached by other programs, and Chrome quits when they close.

mod browsers;
pub mod limits;

use std::{
    env,
    path::{Path, PathBuf},
    process::Stdio,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use command_fds::{CommandFdExt, FdMapping};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Take},
    net::unix::pipe,
    process::{Child, Command},
    time::timeout,
};

pub use browsers::{Browsers, TOO_LATE};
use limits::{CHROME_START, CHROME_STOP, LOAD_TIMEOUT, MAX_CHROME_MESSAGE, OPEN_TIMEOUT};

pub struct Chrome {
    input: pipe::Sender,
    output: Take<BufReader<pipe::Receiver>>,
    last_id: u64,
    child: Child,
    /// Removed after Chrome is gone, so it comes last.
    _profile: TempDir,
}

/// The paper of a document.
pub struct Paper {
    pub width: f64,
    pub height: f64,
    pub landscape: bool,
    /// Top, right, bottom and left, in inches.
    pub margins: [f64; 4],
}

/// A page that is open, with cookies and storage of its own.
pub struct Tab {
    context: String,
    session: String,
    frame: String,
    /// The empty page that it starts with.
    first: String,
}

fn text(value: &Value) -> Result<String, String> {
    value.as_str().map(str::to_owned).ok_or_else(|| "unexpected answer from Chrome".into())
}

/// Chrome refuses to keep pages apart from the system for root, and containers
/// seldom allow it.
pub fn can_be_apart() -> bool {
    !rustix::process::geteuid().is_root() && !Path::new("/.dockerenv").exists()
}

/// Whether there is a Chrome to start.
pub fn is_installed() -> bool {
    program().is_some()
}

/// Where Chrome is: the variables Puppeteer uses, its cache, or the system.
fn program() -> Option<PathBuf> {
    if let Some(path) = env::var_os("PUPPETEER_EXECUTABLE_PATH").filter(|path| !path.is_empty()) {
        return Some(path.into());
    }
    let cache = env::var_os("PUPPETEER_CACHE_DIR")
        .map(PathBuf::from)
        .or_else(|| Some(env::home_dir()?.join(".cache/puppeteer")));
    let cached = cache.and_then(|cache| {
        let versions = std::fs::read_dir(cache.join("chrome")).ok()?;
        let programs = versions.flatten().flat_map(|version| {
            [
                "chrome-linux64/chrome",
                "chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
                "chrome-mac-x64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
            ]
            .map(|program| version.path().join(program))
        });
        programs.filter(|program| program.is_file()).max()
    });
    cached.or_else(|| {
        let path = env::var_os("PATH").unwrap_or_default();
        let dirs: Vec<_> = env::split_paths(&path).collect();
        let names = ["chromium", "chromium-browser", "google-chrome-stable", "google-chrome"];
        names
            .iter()
            .flat_map(|name| dirs.iter().map(move |dir| dir.join(name)))
            .chain(["/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into()])
            .find(|program| program.is_file())
    })
}

impl Chrome {
    /// `apart` keeps pages that break out of Chrome away from the system.
    pub async fn start(apart: bool) -> Result<Self, String> {
        let program = program().ok_or("Chrome is not installed")?;
        let failed = |error: std::io::Error| format!("Chrome did not start: {error}");
        let profile = tempfile::Builder::new().prefix("rigo-chrome-").tempdir().map_err(failed)?;
        let (input, its_input) = pipe::pipe().map_err(failed)?;
        let (its_output, output) = pipe::pipe().map_err(failed)?;
        let mut command = Command::new(program);
        command
            .args([
                "--headless",
                "--disable-gpu",
                "--disable-dev-shm-usage",
                "--disable-extensions",
                "--disable-sync",
                "--disable-background-networking",
                "--disable-component-update",
                "--no-first-run",
                "--no-default-browser-check",
                "--mute-audio",
                "--remote-debugging-pipe",
            ])
            .args(if apart { &[][..] } else { &["--no-sandbox", "--disable-setuid-sandbox"] })
            .arg(format!("--user-data-dir={}", profile.path().display()))
            // Chrome makes more folders, and has no time to remove them.
            .env("TMPDIR", profile.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .fd_mappings(vec![
                FdMapping { parent_fd: its_input.into_blocking_fd().map_err(failed)?, child_fd: 3 },
                FdMapping { parent_fd: its_output.into_blocking_fd().map_err(failed)?, child_fd: 4 },
            ])
            .map_err(|error| format!("Chrome did not start: {error}"))?;
        let child = command.spawn().map_err(failed)?;
        // Holds our copies of Chrome's ends, which would keep the pipes open.
        drop(command);
        let mut chrome = Self {
            input,
            output: BufReader::new(output).take(0),
            last_id: 0,
            child,
            _profile: profile,
        };
        timeout(CHROME_START, chrome.call(None, "Browser.getVersion", json!({})))
            .await
            .map_err(|_| "Browser launch timed out after 30s")??;
        Ok(chrome)
    }

    pub async fn stop(mut self) {
        // Its own processes end with it only when it is asked to.
        let _ = timeout(CHROME_STOP, async {
            let _ = self.send(None, "Browser.close", json!({})).await;
            let _ = self.child.wait().await;
        })
        .await;
        let _ = self.child.kill().await;
    }

    async fn message(&mut self) -> Result<Value, String> {
        let mut message = Vec::new();
        self.output.set_limit(MAX_CHROME_MESSAGE as u64);
        self.output.read_until(0, &mut message).await.map_err(|error| error.to_string())?;
        if message.pop() != Some(0) {
            return Err("Chrome stopped or sent too much".into());
        }
        serde_json::from_slice(&message).map_err(|error| error.to_string())
    }

    async fn send(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<u64, String> {
        self.last_id += 1;
        let mut message = json!({ "id": self.last_id, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = session.into();
        }
        let mut message = message.to_string().into_bytes();
        message.push(0);
        self.input.write_all(&message).await.map_err(|error| error.to_string())?;
        Ok(self.last_id)
    }

    async fn call(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<Value, String> {
        let id = self.send(session, method, params).await?;
        loop {
            let mut message = self.message().await?;
            if message["id"] == id {
                return match message["error"]["message"].as_str() {
                    Some(error) => Err(error.into()),
                    None => Ok(message["result"].take()),
                };
            }
        }
    }

    /// Opens an empty page. After an error or when cancelled, this Chrome must
    /// not be used again, here and below.
    pub async fn open(&mut self) -> Result<Tab, String> {
        let context = self.call(None, "Target.createBrowserContext", json!({})).await?;
        let context = text(&context["browserContextId"])?;
        let target = json!({ "url": "about:blank", "browserContextId": context });
        let target = text(&self.call(None, "Target.createTarget", target).await?["targetId"])?;
        let session = json!({ "targetId": target, "flatten": true });
        let session = text(&self.call(None, "Target.attachToTarget", session).await?["sessionId"])?;
        self.call(Some(&session), "Page.enable", json!({})).await?;
        let frames = self.call(Some(&session), "Page.getFrameTree", json!({})).await?;
        let frame = &frames["frameTree"]["frame"];
        let tab = Tab { context, frame: text(&frame["id"])?, first: text(&frame["loaderId"])?, session };
        self.call(Some(&tab.session), "Page.setLifecycleEventsEnabled", json!({ "enabled": true })).await?;
        Ok(tab)
    }

    pub async fn close(&mut self, tab: Tab) -> Result<(), String> {
        self.call(None, "Target.disposeBrowserContext", json!({ "browserContextId": tab.context })).await.map(|_| ())
    }

    /// Goes to an address and waits until the page is loaded and the network is
    /// quiet, at the size of a screen.
    pub async fn visit(&mut self, tab: &Tab, url: &str, (width, height): (u32, u32)) -> Result<(), String> {
        let size = json!({ "width": width, "height": height, "deviceScaleFactor": 1, "mobile": false });
        self.call(Some(&tab.session), "Emulation.setDeviceMetricsOverride", size).await?;
        let wait = async {
            let id = self.send(Some(&tab.session), "Page.navigate", json!({ "url": url })).await?;
            self.settled(tab, id, true).await
        };
        let late = |_| format!("Navigation timeout of {} ms exceeded", OPEN_TIMEOUT.as_millis());
        timeout(OPEN_TIMEOUT, wait).await.map_err(late)?
    }

    /// What a script says. It must not trust the page, which may change what the
    /// script uses.
    pub async fn ask(&mut self, tab: &Tab, script: &str) -> Result<Value, String> {
        let asked = json!({ "expression": script, "returnByValue": true });
        let mut answer = self.call(Some(&tab.session), "Runtime.evaluate", asked).await?;
        if !answer["exceptionDetails"].is_null() {
            return Err("the script failed in the page".into());
        }
        Ok(answer["result"]["value"].take())
    }

    /// A picture of what is seen of the page, as PNG.
    pub async fn picture(&mut self, tab: &Tab) -> Result<Vec<u8>, String> {
        let picture = self.call(Some(&tab.session), "Page.captureScreenshot", json!({ "format": "png" })).await?;
        STANDARD.decode(text(&picture["data"])?).map_err(|error| error.to_string())
    }

    /// Prints a document as PDF.
    pub async fn print(&mut self, html: &str, page: &Paper) -> Result<Vec<u8>, String> {
        let tab = self.open().await?;
        let late = |_| format!("Navigation timeout of {} ms exceeded", LOAD_TIMEOUT.as_millis());
        timeout(LOAD_TIMEOUT, self.load(&tab, html)).await.map_err(late)??;
        let [top, right, bottom, left] = page.margins;
        let options = json!({
            "paperWidth": page.width, "paperHeight": page.height, "landscape": page.landscape,
            "marginTop": top, "marginRight": right, "marginBottom": bottom, "marginLeft": left,
            "printBackground": true, "preferCSSPageSize": true, "generateTaggedPDF": true,
        });
        let pdf = self.call(Some(&tab.session), "Page.printToPDF", options).await?;
        self.close(tab).await?;
        STANDARD.decode(text(&pdf["data"])?).map_err(|error| error.to_string())
    }

    /// Shows a document and waits until it is loaded and the network is quiet.
    async fn load(&mut self, tab: &Tab, html: &str) -> Result<(), String> {
        // Opening the document again starts a new life cycle.
        let script = format!(
            "document.open();document.write({});document.close();",
            Value::from(html)
        );
        let id = self.send(Some(&tab.session), "Runtime.evaluate", json!({ "expression": script })).await?;
        self.settled(tab, id, false).await
    }

    /// Waits for the end of loading, after message `id` which starts it. `moved`
    /// is for another address: what the first page does is not counted then.
    async fn settled(&mut self, tab: &Tab, id: u64, moved: bool) -> Result<(), String> {
        let (mut loaded, mut quiet) = (false, false);
        while !(loaded && quiet) {
            let message = self.message().await?;
            if message["id"] == id
                && let Some(error) = message["error"]["message"].as_str().or(message["result"]["errorText"].as_str())
            {
                return Err(error.into());
            }
            let of = &message["params"];
            if message["method"] == "Page.lifecycleEvent" && of["frameId"] == *tab.frame && !(moved && of["loaderId"] == *tab.first) {
                match message["params"]["name"].as_str() {
                    Some("init") => (loaded, quiet) = (false, false),
                    Some("load") => loaded = true,
                    Some("networkIdle") => quiet = true,
                    _ => {}
                }
            }
        }
        Ok(())
    }
}
