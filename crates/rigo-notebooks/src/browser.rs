//! Asks Google from its own page, in a Chrome with the cookies of a person.
//! Google refuses the same requests from other programs.

use std::{sync::Arc, time::Instant};

use parking_lot::Mutex;
use rigo_chrome::{Chrome, Tab, can_be_apart, limits::CHROME_IDLE};
use serde_json::{Value, json};
use tokio::{sync::{OwnedSemaphorePermit, Semaphore}, time::{sleep, timeout}};

use crate::{
    limits::{CHROME_WAIT, GOOGLE_TIMEOUT, MAX_ANSWER, MAX_CHROMES},
    people::{Cookies, Person},
    words::{Failure, Tokens},
};

const USUAL_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) \
    Chrome/121.0.0.0 Safari/537.36";
const TOO_LATE: &str = "NotebookLM did not answer in time. Please try again.";

struct Session {
    chrome: Chrome,
    tab: Tab,
    tokens: Tokens,
    person: String,
    cookies: Arc<Cookies>,
}

struct Taken {
    session: Session,
    _place: OwnedSemaphorePermit,
}

#[derive(Default)]
struct Free {
    kept: Vec<(Session, Instant)>,
    /// Someone looks after those that are kept.
    watched: bool,
}

pub struct Google {
    /// Its address, without a slash at the end.
    base: String,
    places: Arc<Semaphore>,
    free: Arc<Mutex<Free>>,
}

/// A script that asks the server of the page, and gives what it said.
fn script(path: &str, query: Option<Value>, form: Option<Value>) -> String {
    let query = query.map_or(String::new(), |query| format!(" + '?' + new URLSearchParams({query})"));
    let form = form.map_or(String::new(), |form| {
        format!("method: 'POST', headers: {{ 'X-Same-Domain': '1' }}, body: new URLSearchParams({form}),")
    });
    format!(
        "(async () => {{
            const answer = await fetch({}{query}, {{ {form} credentials: 'include' }});
            const text = await answer.text();
            return {{ status: answer.status, url: answer.url, text: text.length > {MAX_ANSWER} ? null : text }};
        }})()",
        Value::from(path)
    )
}

impl Session {
    async fn start(base: &str, person: &str, cookies: Arc<Cookies>) -> Result<Self, Failure> {
        let mut chrome = Chrome::start_with(can_be_apart(), &["--disable-blink-features=AutomationControlled"]).await?;
        let mut tab = chrome.open().await?;
        chrome.call_itself(&mut tab, cookies.agent.as_deref().unwrap_or(USUAL_AGENT)).await?;
        chrome.give(&tab, &cookies.list).await?;
        let is_here = |url: &str| url.strip_prefix(base).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
        // It leads to another server to sign in.
        if !is_here(&chrome.go(&tab, &format!("{base}/")).await?) {
            return Err(Failure::SignIn);
        }
        let mut page = chrome.wait_for(&tab, &script("/", None, None)).await?;
        if !is_here(page["url"].as_str().unwrap_or_default()) {
            return Err(Failure::SignIn);
        }
        let page = page["text"].take();
        let tokens = Tokens::read(page.as_str().unwrap_or_default()).ok_or(Failure::SignIn)?;
        Ok(Self { chrome, tab, tokens, person: person.to_owned(), cookies })
    }

    async fn post(&mut self, path: &str, question: Option<&str>, asked: &Value) -> Result<String, Failure> {
        let mut number = [0; 2];
        getrandom::fill(&mut number).map_err(|error| error.to_string())?;
        let number = 100_000 + u32::from(u16::from_ne_bytes(number));
        let Tokens { at, version, session } = &self.tokens;
        let mut query = json!({ "bl": version, "f.sid": session, "hl": "en", "rt": "c", "_reqid": number.to_string() });
        if let Some(question) = question {
            query["rpcids"] = question.into();
            query["source-path"] = "/".into();
        }
        let form = json!({ "f.req": asked.to_string(), "at": at });
        let answer = self.chrome.wait_for(&self.tab, &script(path, Some(query), Some(form))).await;
        let mut answer = answer.map_err(|why| {
            tracing::warn!("cannot ask NotebookLM: {why}");
            "NotebookLM cannot be reached. Please try again."
        })?;
        match answer["status"].as_u64() {
            Some(401) => return Err(Failure::SignIn),
            Some(200..=299) => {}
            status => return Err(format!("NotebookLM answered with status {}", status.unwrap_or_default()).into()),
        }
        match answer["text"].take() {
            Value::String(text) => Ok(text),
            _ => Err("NotebookLM answered too much".into()),
        }
    }
}

impl Google {
    pub fn new(base: &str) -> Self {
        let base = base.trim_end_matches('/').to_owned();
        Self { base, places: Arc::new(Semaphore::new(MAX_CHROMES)), free: Arc::default() }
    }

    /// The page of a person, from the last time or a new one. It is not used again
    /// unless it is given back.
    async fn take(&self, person: &Person) -> Result<Taken, Failure> {
        let cookies = person.cookies().ok_or(Failure::SignIn)?;
        let place = timeout(CHROME_WAIT, self.places.clone().acquire_owned()).await;
        let Ok(Ok(place)) = place else { return Err("Too many people use NotebookLM now. Please try again.".into()) };
        let (mut kept, mut old) = (None, Vec::new());
        {
            let mut free = self.free.lock();
            let all = std::mem::take(&mut free.kept);
            for (session, since) in all {
                if session.person != person.name {
                    free.kept.push((session, since));
                } else if kept.is_none() && Arc::ptr_eq(&session.cookies, &cookies) {
                    kept = Some(session);
                } else if Arc::ptr_eq(&session.cookies, &cookies) {
                    free.kept.push((session, since));
                } else {
                    old.push(session);
                }
            }
            // This one, others at work, and those kept.
            let working = MAX_CHROMES - self.places.available_permits();
            while working + free.kept.len() > MAX_CHROMES && !free.kept.is_empty() {
                old.push(free.kept.remove(0).0);
            }
        }
        for session in old {
            session.chrome.stop().await;
        }
        let session = match kept {
            Some(session) => session,
            None => {
                let started = timeout(GOOGLE_TIMEOUT, Session::start(&self.base, &person.name, cookies)).await;
                started.unwrap_or_else(|_| Err(TOO_LATE.into()))?
            }
        };
        Ok(Taken { session, _place: place })
    }

    fn give_back(&self, taken: Taken) {
        let mut free = self.free.lock();
        free.kept.push((taken.session, Instant::now()));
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
                for (session, _) in idle {
                    session.chrome.stop().await;
                }
                if ends {
                    break;
                }
            }
        });
    }

    async fn post(&self, person: &Person, path: &str, question: Option<&str>, asked: &Value) -> Result<String, Failure> {
        let mut taken = self.take(person).await?;
        let work = timeout(GOOGLE_TIMEOUT, taken.session.post(path, question, asked)).await;
        match work.unwrap_or_else(|_| Err(TOO_LATE.into())) {
            Ok(text) => {
                self.give_back(taken);
                Ok(text)
            }
            Err(failure) => {
                // The next one gets a new page, with new tokens.
                taken.session.chrome.stop().await;
                Err(failure)
            }
        }
    }

    /// Asks a question of this name.
    pub async fn ask(&self, person: &Person, question: &str, asked: &Value) -> Result<Option<Value>, Failure> {
        let asked = json!([[[question, asked.to_string(), null, "generic"]]]);
        let text = self.post(person, "/_/LabsTailwindUi/data/batchexecute", Some(question), &asked).await?;
        let answer = crate::words::answer(&text, question);
        if answer == Err(Failure::SignIn) {
            self.forget(person).await;
        }
        answer
    }

    /// Asks the AI, which answers in many parts.
    pub async fn talk(&self, person: &Person, asked: &Value) -> Result<String, Failure> {
        const PATH: &str = "/_/LabsTailwindUi/data/google.internal.labs.tailwind.orchestration.v1.\
            LabsTailwindOrchestrationService/GenerateFreeFormStreamed";
        self.post(person, PATH, None, &json!([null, asked.to_string()])).await
    }

    /// A picture, from another server of Google.
    pub async fn get(&self, person: &Person, url: &str) -> Result<Vec<u8>, Failure> {
        const ACCEPT: &str = "image/webp,image/apng,image/png,image/jpeg,image/*;q=0.8";
        let mut taken = self.take(person).await?;
        let Session { chrome, tab, .. } = &mut taken.session;
        match timeout(GOOGLE_TIMEOUT, chrome.get(tab, url, &format!("{}/", self.base), ACCEPT)).await {
            Ok(Ok(found)) => {
                self.give_back(taken);
                if !(200..300).contains(&found.status) {
                    return Err(format!("the picture could not be downloaded: status {}", found.status).into());
                }
                Ok(found.body)
            }
            failed => {
                taken.session.chrome.stop().await;
                Err(failed.map_or_else(|_| TOO_LATE.to_owned(), |failed| failed.err().unwrap_or_default()).into())
            }
        }
    }

    /// Ends the pages of a person, which are of no use any more.
    async fn forget(&self, person: &Person) {
        let old: Vec<_> = self.free.lock().kept.extract_if(.., |(session, _)| session.person == person.name).collect();
        for (session, _) in old {
            session.chrome.stop().await;
        }
    }

    pub async fn stop(&self) {
        let kept = std::mem::take(&mut self.free.lock().kept);
        for (session, _) in kept {
            session.chrome.stop().await;
        }
    }
}
