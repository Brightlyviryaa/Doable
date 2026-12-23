//! Who uses this, and the cookies their browser brought. Those are only kept in
//! memory, and not for long.

use std::{collections::{HashMap, VecDeque}, sync::Arc, time::{Duration, Instant}};

use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::{sync::{broadcast, watch}, time::timeout};

use crate::limits::{COOKIES_AGE, MAX_COOKIES, MAX_KNOWN, MAX_PEOPLE};

pub struct Cookies {
    /// The way Chrome takes them.
    pub list: Vec<Value>,
    /// The browser they are from.
    pub agent: Option<String>,
    pub since: Instant,
}

impl Cookies {
    /// Takes those that are for a site, from what an extension of Chrome says.
    fn read(given: &[Value], sites: &[String], agent: Option<String>) -> Result<Self, String> {
        let mut list = Vec::new();
        let mut size = 0;
        for cookie in given {
            let text = |name: &str| cookie[name].as_str().unwrap_or_default();
            let (domain, name, value) = (text("domain"), text("name"), text("value"));
            let host = domain.trim_start_matches('.');
            let is_of = |site: &String| host == site || host.strip_suffix(site.as_str()).is_some_and(|rest| rest.ends_with('.'));
            if !sites.iter().any(is_of) {
                continue;
            }
            size += name.len() + value.len() + 100;
            if size > MAX_COOKIES {
                return Err("too many cookies".into());
            }
            let path = Some(text("path")).filter(|path| path.starts_with('/')).unwrap_or("/");
            let secure = cookie["secure"] == true;
            let mut taken = json!({
                "name": name, "value": value, "path": path, "secure": secure, "httpOnly": cookie["httpOnly"] == true,
                "url": format!("{}://{host}{path}", if secure { "https" } else { "http" }),
                "sameSite": match text("sameSite") {
                    "strict" => "Strict",
                    "no_restriction" => "None",
                    _ => "Lax",
                },
            });
            // Without a domain, it is only for this host.
            if domain.starts_with('.') {
                taken["domain"] = domain.into();
            }
            if cookie["expirationDate"].is_number() {
                taken["expires"] = cookie["expirationDate"].clone();
            }
            list.push(taken);
        }
        Ok(Self { list, agent, since: Instant::now() })
    }

    fn is_fresh(&self) -> bool {
        self.since.elapsed() < COOKIES_AGE
    }
}

/// Where a source is.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub notebook: String,
    pub source: String,
}

#[derive(Clone)]
pub struct Active {
    pub url: String,
    pub notebook: String,
    pub sources: Option<Vec<String>>,
    pub at: u64,
}

pub struct Person {
    /// Empty for whoever uses this alone, without a name.
    pub name: String,
    cookies: watch::Sender<Option<Arc<Cookies>>>,
    /// Tells their browser to bring new ones.
    sign_in: broadcast::Sender<()>,
    /// Two requests at once must not make two notebooks.
    pub preparing: tokio::sync::Mutex<()>,
    known: Mutex<VecDeque<(String, Place)>>,
    pub active: Mutex<Option<Active>>,
    seen: Mutex<Instant>,
}

impl Person {
    fn new(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            cookies: watch::channel(None).0,
            sign_in: broadcast::channel(4).0,
            preparing: tokio::sync::Mutex::default(),
            known: Mutex::default(),
            active: Mutex::default(),
            seen: Mutex::new(Instant::now()),
        }
    }

    pub fn cookies(&self) -> Option<Arc<Cookies>> {
        self.cookies.borrow().clone().filter(|cookies| cookies.is_fresh())
    }

    /// Whether newer ones than `since` came in time.
    pub async fn newer(&self, since: Instant, limit: Duration) -> bool {
        let mut cookies = self.cookies.subscribe();
        let came = cookies.wait_for(|now| now.as_ref().is_some_and(|now| now.since > since));
        matches!(timeout(limit, came).await, Ok(Ok(_)))
    }

    pub fn ask_to_sign_in(&self) {
        // Nobody may be listening.
        let _ = self.sign_in.send(());
    }

    pub fn listen(&self) -> broadcast::Receiver<()> {
        self.sign_in.subscribe()
    }

    pub fn place(&self, url: &str) -> Option<Place> {
        self.known.lock().iter().find(|(known, _)| known == url).map(|(_, place)| place.clone())
    }

    /// Remembers where a source is, or forgets it.
    pub fn remember(&self, url: &str, place: Option<&Place>) {
        let mut known = self.known.lock();
        known.retain(|(known, _)| known != url);
        if let Some(place) = place {
            known.truncate(MAX_KNOWN - 1);
            known.push_front((url.to_owned(), place.clone()));
        }
    }
}

pub struct People {
    all: Mutex<HashMap<String, Arc<Person>>>,
    /// Whose cookies are taken.
    sites: Vec<String>,
}

impl People {
    pub fn new(sites: Vec<String>) -> Self {
        Self { all: Mutex::default(), sites }
    }

    pub fn find(&self, name: &str) -> Option<Arc<Person>> {
        let person = self.all.lock().get(name).cloned()?;
        *person.seen.lock() = Instant::now();
        Some(person)
    }

    /// Someone, who may be new. `None` when too many are here.
    pub fn meet(&self, name: &str) -> Option<Arc<Person>> {
        if let Some(person) = self.find(name) {
            return Some(person);
        }
        let mut all = self.all.lock();
        if all.len() >= MAX_PEOPLE {
            let idle = all.values().filter(|person| Arc::strong_count(person) == 1);
            let oldest = idle.min_by_key(|person| *person.seen.lock())?.name.clone();
            all.remove(&oldest);
        }
        let new = || Arc::new(Person::new(name));
        Some(all.entry(name.to_owned()).or_insert_with(new).clone())
    }

    /// Takes the cookies of someone, and says how many are of use.
    pub fn bring(&self, name: &str, cookies: &[Value], agent: Option<String>) -> Result<usize, String> {
        let cookies = Cookies::read(cookies, &self.sites, agent)?;
        let count = cookies.list.len();
        let person = self.meet(name).ok_or("too many people use this server")?;
        person.cookies.send_replace(Some(Arc::new(cookies)));
        Ok(count)
    }

    /// Forgets cookies that are too old, and who has been away for as long.
    pub fn sweep(&self) {
        self.all.lock().retain(|_, person| {
            person.cookies.send_if_modified(|cookies| cookies.take_if(|cookies| !cookies.is_fresh()).is_some());
            Arc::strong_count(person) > 1 || person.cookies.borrow().is_some() || person.seen.lock().elapsed() < COOKIES_AGE
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_cookies_for_google_are_taken() {
        let given = json!([
            { "name": "a", "value": "1", "domain": ".google.com", "path": "/", "secure": true, "httpOnly": true,
              "sameSite": "no_restriction", "expirationDate": 2e9 },
            { "name": "b", "value": "2", "domain": "notebooklm.google.com", "path": "/x", "secure": false },
            { "name": "c", "value": "3", "domain": ".bank.com", "path": "/" },
            { "name": "d", "value": "4", "domain": "evilgoogle.com", "path": "/" },
            "nothing",
        ]);
        let cookies = Cookies::read(given.as_array().unwrap(), &["google.com".into()], None).unwrap();
        assert_eq!(cookies.list, [
            json!({ "name": "a", "value": "1", "path": "/", "secure": true, "httpOnly": true, "sameSite": "None",
                "url": "https://google.com/", "domain": ".google.com", "expires": 2e9 }),
            json!({ "name": "b", "value": "2", "path": "/x", "secure": false, "httpOnly": false, "sameSite": "Lax",
                "url": "http://notebooklm.google.com/x" }),
        ]);
        let large = json!([{ "name": "a", "value": "x".repeat(MAX_COOKIES), "domain": ".google.com" }]);
        assert!(Cookies::read(large.as_array().unwrap(), &["google.com".into()], None).is_err());
    }

    #[test]
    fn people_make_room() {
        let people = People::new(vec![]);
        let first = people.meet("0").unwrap();
        for name in 1..MAX_PEOPLE + 10 {
            assert!(people.meet(&name.to_string()).is_some());
        }
        assert_eq!(people.all.lock().len(), MAX_PEOPLE);
        assert!(people.find("0").is_some(), "one who is busy stays");
        assert!(people.find("1").is_none());
        for url in 0..MAX_KNOWN + 5 {
            first.remember(&url.to_string(), Some(&Place { notebook: "n".into(), source: "s".into() }));
        }
        assert_eq!(first.known.lock().len(), MAX_KNOWN);
        assert!(first.place("0").is_none() && first.place("50").is_some());
        first.remember("50", None);
        assert!(first.place("50").is_none());
    }

    #[tokio::test]
    async fn old_cookies_are_forgotten() {
        let people = People::new(vec!["google.com".into()]);
        let start = Instant::now();
        let given = [json!({ "name": "a", "value": "1", "domain": ".google.com" })];
        assert_eq!(people.bring("ani", &given, None), Ok(1));
        let ani = people.find("ani").unwrap();
        assert!(ani.newer(start, Duration::from_millis(10)).await);
        assert!(!ani.newer(Instant::now(), Duration::from_millis(10)).await);
        people.sweep();
        assert!(ani.cookies().is_some());
        let Some(old) = start.checked_sub(COOKIES_AGE) else { return };
        ani.cookies.send_replace(Some(Arc::new(Cookies { list: vec![], agent: None, since: old })));
        assert!(ani.cookies().is_none());
        people.sweep();
        assert!(ani.cookies.borrow().is_none());
    }
}
