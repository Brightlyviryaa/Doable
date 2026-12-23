//! What is done with notebooks: finding or making the one for a source, asking
//! about it, and having pictures drawn.

use std::{collections::HashSet, time::Duration};

use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::Url;
use serde_json::{Value, json};
use tokio::time::sleep;

use crate::{
    browser::Google,
    limits::{MAX_LOOKS, MAX_LOOKS_FOR_NOTHING},
    people::{Person, Place},
    words::{self, Candidate, Drawing, Failure, Notebook, Source},
};

const CREATE_NOTEBOOK: &str = "CCqFvf";
const ADD_SOURCE: &str = "izAoDd";
const DRAW: &str = "R7cb6c";
const LIST_DRAWINGS: &str = "gArtLc";
const OPEN_NOTEBOOK: &str = "rLM1Ne";
const LIST_NOTEBOOKS: &str = "wXbhsf";

const NOT_IMPORTED: &str = "This video could not be imported into NotebookLM. The most common reason is that the video has \
    no transcript or captions available. Try a different video that has auto-generated or manual captions.";
const NOT_DOWNLOADED: &str = "The infographic was generated but its image could not be downloaded from Google. This is \
    usually transient — please try generating the infographic again.";
const UNREADABLE: &str = "The sources of this notebook could not be read. Please try again.";

pub struct Work {
    pub google: Google,
    /// The servers that have the pictures.
    pub pictures: String,
    /// How long Google may take to read a new source.
    pub settle: Duration,
    /// Between two looks for a picture.
    pub look: Duration,
}

fn options() -> Value {
    json!([1, null, null, null, null, null, null, null, null, null, [1]])
}

impl Work {
    pub async fn notebooks(&self, person: &Person) -> Result<Vec<Notebook>, Failure> {
        let asked = json!([null, 1, null, [2, null, null, options()], null, [[null, null, []], [[]], [null, []]]]);
        let listed = self.google.ask(person, LIST_NOTEBOOKS, &asked).await?;
        Ok(listed.map(|listed| words::notebooks(&listed)).unwrap_or_default())
    }

    pub async fn sources(&self, person: &Person, notebook: &str) -> Result<Vec<Source>, Failure> {
        let opened = self.google.ask(person, OPEN_NOTEBOOK, &json!([notebook, null, [2], null, 0])).await?;
        // Nothing at all may also be a hiccup.
        let sources = opened.as_ref().and_then(words::sources);
        sources.ok_or_else(|| UNREADABLE.into())
    }

    /// Finds or makes the notebook for a source, and remembers it. `chosen` is what
    /// someone answered when there were several.
    pub async fn prepare(&self, person: &Person, url: &str, chosen: Option<&str>) -> Result<Place, Failure> {
        let _one = person.preparing.lock().await;
        let of = words::notebook_of(url);
        let place = if let Some(notebook) = chosen.or(of) {
            let known = person.place(url).filter(|known| known.notebook == notebook);
            if let Some(known) = known {
                return Ok(known);
            }
            let sources = self.sources(person, notebook).await?;
            let same = sources.iter().find(|source| source.url.as_deref() == Some(url));
            let source = same.or(sources.first()).ok_or("There are no sources in this notebook.")?;
            Place { notebook: notebook.to_owned(), source: source.id.clone() }
        } else {
            self.find(person, url).await?
        };
        person.remember(url, Some(&place));
        Ok(place)
    }

    async fn find(&self, person: &Person, url: &str) -> Result<Place, Failure> {
        // What the account has now: people also delete notebooks, and make them
        // elsewhere.
        let (mut found, mut is_listed) = (Vec::new(), false);
        match self.notebooks(person).await {
            Ok(all) => {
                is_listed = true;
                for one in all {
                    if let Some(source) = one.sources.into_iter().find(|source| source.url.as_deref() == Some(url)) {
                        found.push(Candidate { notebook: one.id, source: source.id, title: one.title });
                    }
                }
            }
            Err(Failure::SignIn) => return Err(Failure::SignIn),
            Err(failure) => tracing::warn!("the notebooks cannot be listed: {failure:?}"),
        }
        if let Some(known) = person.place(url) {
            // One that is not listed may be further down in a long list.
            if found.iter().any(|one| one.notebook == known.notebook) {
                return Ok(known);
            }
            match self.sources(person, &known.notebook).await {
                Ok(sources) if sources.is_empty() => {}
                Err(Failure::SignIn) => return Err(Failure::SignIn),
                // Google was reached, and has no such notebook.
                Err(Failure::Other(why)) if is_listed && (why == UNREADABLE || why.contains("rejected the request")) => {}
                _ => return Ok(known),
            }
            person.remember(url, None);
        }
        if found.len() > 1 {
            return Err(Failure::Which(found));
        }
        if let Some(one) = found.pop() {
            return Ok(Place { notebook: one.notebook, source: one.source });
        }
        let place = self.make(person, url).await?;
        // Whatever happens next, it is not made again.
        person.remember(url, Some(&place));
        sleep(self.settle).await;
        match self.sources(person, &place.notebook).await {
            Ok(sources) if !sources.iter().any(|source| source.id == place.source && !source.title.is_empty()) => {
                person.remember(url, None);
                Err(NOT_IMPORTED.into())
            }
            Err(Failure::SignIn) => Err(Failure::SignIn),
            _ => Ok(place),
        }
    }

    async fn make(&self, person: &Person, url: &str) -> Result<Place, Failure> {
        let made = self.google.ask(person, CREATE_NOTEBOOK, &json!(["", null, null, [2], options()])).await?;
        let notebook = made.as_ref().and_then(|made| made[2].as_str());
        let notebook = notebook.ok_or("NotebookLM did not make a notebook. This is usually transient — please retry.")?;
        let source = json!([null, null, null, null, null, null, null, [url], null, null, 1]);
        let added = self.google.ask(person, ADD_SOURCE, &json!([[source], notebook, [2], options()])).await?;
        let source = added.as_ref().and_then(words::added).ok_or(NOT_IMPORTED)?;
        Ok(Place { notebook: notebook.to_owned(), source })
    }

    pub async fn ask(&self, person: &Person, place: &Place, question: &str) -> Result<String, Failure> {
        let asked = json!([
            [[[place.source]]], question, null, [2, null, [1], [1]], null, null, null, place.notebook, 1,
        ]);
        let said = self.google.talk(person, &asked).await?;
        words::written(&said).ok_or_else(|| "NotebookLM gave no answer. Please try again.".into())
    }

    fn is_picture(&self, text: &str) -> bool {
        text.starts_with("data:image/")
            || Url::parse(text).is_ok_and(|url| {
                let host = url.host_str().unwrap_or_default();
                let is_there = host.strip_suffix(self.pictures.as_str()).is_some_and(|rest| rest.is_empty() || rest.ends_with('.'));
                is_there && matches!(url.scheme(), "http" | "https")
            })
    }

    async fn drawings(&self, person: &Person, notebook: &str) -> Result<Vec<Drawing>, Failure> {
        let listed = self.google.ask(person, LIST_DRAWINGS, &json!([[2], notebook])).await?;
        Ok(listed.map(|listed| words::drawings(&listed, &|text| self.is_picture(text))).unwrap_or_default())
    }

    pub async fn has_picture(&self, person: &Person, notebook: &str) -> Result<bool, Failure> {
        Ok(self.drawings(person, notebook).await?.iter().any(|one| one.picture.is_some()))
    }

    /// The address of an infographic of a source. One that is there is used, unless
    /// a new one is wanted. While one is being drawn, no other is begun.
    pub async fn draw(&self, person: &Person, place: &Place, new: bool) -> Result<String, Failure> {
        let drawings = self.drawings(person, &place.notebook).await?;
        if !new && let Some(picture) = drawings.iter().find_map(|one| one.picture.clone()) {
            return Ok(picture);
        }
        let is_being_drawn = drawings.iter().any(|one| one.picture.is_none());
        let before: HashSet<_> = drawings.into_iter().filter(|one| one.picture.is_some()).map(|one| one.id).collect();
        if !is_being_drawn {
            let what = json!([
                null, null, 7, [[[place.source]]], null, null, null, null, null, null, null, null, null, null,
                [[null, null, null, 1, 2]],
            ]);
            self.google.ask(person, DRAW, &json!([[2], place.notebook, what])).await?;
        }
        let mut is_begun = false;
        for look in 0..MAX_LOOKS {
            match self.drawings(person, &place.notebook).await {
                Ok(drawings) => {
                    let (begun, picture) = words::fresh(&drawings, &before);
                    is_begun |= begun;
                    if let Some(picture) = picture {
                        return Ok(picture);
                    }
                }
                Err(Failure::Other(why)) if !why.contains("rejected the request") => {
                    tracing::warn!("cannot look for a picture: {why}");
                }
                Err(failure) => return Err(failure),
            }
            if !is_begun && look >= MAX_LOOKS_FOR_NOTHING {
                return Err("NotebookLM never created an infographic — the generation was not accepted (possibly a daily quota \
                    limit or an unsupported source). Check the NotebookLM Studio panel.".into());
            }
            sleep(self.look).await;
        }
        Err("The infographic is still rendering on NotebookLM's side after ~15 minutes. It is in the Studio panel and may \
            finish shortly — check there.".into())
    }

    /// Gets a picture, with another try or two.
    pub async fn picture(&self, person: &Person, url: &str) -> Result<Vec<u8>, Failure> {
        if let Some((_, data)) = url.strip_prefix("data:image/").and_then(|rest| rest.split_once(";base64,")) {
            return STANDARD.decode(data).map_err(|_| NOT_DOWNLOADED.into());
        }
        for pause in [1500, 3000, 0] {
            match self.google.get(person, url).await {
                Ok(bytes) if image::guess_format(&bytes).is_ok() => return Ok(bytes),
                Ok(_) => tracing::warn!("a page came instead of a picture"),
                Err(Failure::Other(why)) => tracing::warn!("a picture cannot be downloaded: {why}"),
                Err(failure) => return Err(failure),
            }
            sleep(Duration::from_millis(pause)).await;
        }
        Err(NOT_DOWNLOADED.into())
    }
}
