//! Where a published project can be visited, and where its files are.

use std::{env::var, path::PathBuf};

use crate::sites::Sites;

/// How this server publishes.
pub struct Publishing {
    /// Whether sites get a name of their own, if somebody decided that.
    pub names: Option<bool>,
    /// The address of this server.
    pub origin: String,
    /// What the paths of sites without a name begin with.
    pub path: String,
    /// Where servers of projects reach the API.
    pub api: String,
}

impl Publishing {
    pub fn new(mode: &str, origin: &str, path: &str, api: String) -> Self {
        let path = path.trim().trim_matches('/');
        Self {
            names: match &*mode.trim().to_lowercase() {
                "path" => Some(false),
                "subdomain" => Some(true),
                _ => None,
            },
            origin: origin.trim_end_matches('/').into(),
            path: format!("/{}", if path.is_empty() { "sites" } else { path }),
            api,
        }
    }

    pub fn from_env(domain: &str, api_port: u16) -> Self {
        let some = |name: &str| var(name).ok().filter(|value| !value.is_empty());
        let origin = some("PUBLISH_BASE_URL").or_else(|| some("NEXT_PUBLIC_APP_URL")).unwrap_or_else(|| format!("https://{domain}"));
        let [mode, path] = ["PUBLISH_MODE", "PUBLISH_PATH_PREFIX"].map(|name| some(name).unwrap_or_default());
        Self::new(&mode, &origin, &path, some("DOABLE_API_ADDR").unwrap_or_else(|| format!("127.0.0.1:{api_port}")))
    }
}

pub struct Place {
    /// The address of the project, which it keeps.
    pub subdomain: String,
    pub url: String,
    /// What the paths of all its files begin with.
    pub base: String,
    pub folder: PathBuf,
    /// Its own name, if it has one.
    pub host: Option<String>,
}

impl Sites {
    pub fn place(&self, subdomain: &str, preview: bool, named: bool) -> Place {
        let folder = PathBuf::from(&self.folder);
        if named {
            let host = self.host(subdomain, preview);
            let folder = folder.join(self.label(subdomain, preview)).join("live");
            return Place { url: format!("https://{host}"), base: "/".into(), folder, host: Some(host), subdomain: subdomain.into() };
        }
        let name = format!("{}{subdomain}", if preview { "p-" } else { "" });
        let base = format!("{}/{name}/", self.publishing.path);
        Place { url: format!("{}{base}", self.publishing.origin), base, folder: folder.join(name), host: None, subdomain: subdomain.into() }
    }
}

/// A short address for a project: the last two words of its name that say
/// something, and some letters that nobody else has.
pub fn address(name: &str) -> Result<String, String> {
    const LETTERS: &[u8; 36] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    const EMPTY: [&str; 13] =
        ["the", "for", "and", "with", "that", "this", "from", "create", "build", "make", "simple", "basic", "new"];
    let name = name.to_lowercase();
    let words = name.split(|letter: char| !letter.is_ascii_alphanumeric()).filter(|word| word.len() > 2 && !EMPTY.contains(word));
    let words: Vec<_> = words.collect();
    let mut text = words[words.len().saturating_sub(2)..].join("-");
    text.truncate(24);
    let mut random = [0; 5];
    getrandom::fill(&mut random).map_err(|error| error.to_string())?;
    let end: String = random.iter().map(|byte| char::from(LETTERS[usize::from(*byte) % LETTERS.len()])).collect();
    let text = text.trim_end_matches('-');
    Ok(format!("{}-{end}", if text.is_empty() { "app" } else { text }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        for (name, start) in [
            ("Build A Simple Portfolio Page", "portfolio-page-"), ("Toko Kue", "toko-kue-"), ("新しい", "app-"),
            ("make it new", "app-"), ("Internationalization Documentation", "internationalization-doc-"),
        ] {
            let address = address(name).unwrap();
            assert_eq!(address.len(), start.len() + 5, "{address}");
            assert!(address.starts_with(start), "{address}");
        }
    }

    #[test]
    fn places() {
        let publishing = |path: &str| Publishing::new(" PATH ", "https://app.example.com/", path, String::new());
        assert_eq!(publishing("").names, Some(false));
        assert_eq!((Publishing::new("Subdomain", "", "", String::new()).names, Publishing::new("x", "", "", String::new()).names), (Some(true), None));
        let mut sites = crate::sites::tests::sites();
        sites.publishing = publishing("_apps/");
        let place = sites.place("foo", true, false);
        assert_eq!((&*place.url, &*place.base), ("https://app.example.com/_apps/p-foo/", "/_apps/p-foo/"));
        assert!(place.folder.ends_with("p-foo") && place.host.is_none());
        sites.publishing = publishing("");
        assert_eq!(sites.place("foo", false, false).url, "https://app.example.com/sites/foo/");
        let place = sites.place("foo", true, true);
        assert_eq!((&*place.url, &*place.base), ("https://t-p-foo.sites.example", "/"));
        assert!(place.folder.ends_with("t-p-foo/live"));
    }
}
