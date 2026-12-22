//! Finds out what is at an address that a user gives.

use reqwest::Url;
use serde_json::{Map, Value, json};
use tokio::time::timeout;

use super::{Error, Mcp, Server, Way, document};
use crate::limits::{DISCOVERY_TIMEOUT, MCP_TIMEOUT};

/// Never fails: what went wrong is in the answer.
pub async fn discover(mcp: &Mcp, url: &str) -> Value {
    let none = |error: String| json!({ "success": false, "method": "none", "error": error });
    let at = match mcp.reach.check(url) {
        Ok(at) => at,
        Err(error) => return none(error.reason),
    };
    match timeout(MCP_TIMEOUT, find(mcp, &at)).await {
        Ok(Ok(found)) => found,
        Ok(Err(error)) => none(match error.status {
            Some(status) => format!("Server returned {status}"),
            None => error.reason,
        }),
        Err(_) => none("the server did not answer in time".into()),
    }
}

async fn find(mcp: &Mcp, at: &Url) -> Result<Value, Error> {
    let host = at.origin().ascii_serialization();
    for path in ["mcp.json", "mcp/server-card.json"] {
        let card = document(mcp, &format!("{host}/.well-known/{path}"), DISCOVERY_TIMEOUT).await;
        let known = |card: &Value| ["serverInfo", "transport", "capabilities"].iter().any(|name| !card[*name].is_null());
        if let Some(card) = card.filter(known) {
            let mut found = from_card(card, at);
            let url = found["mcpEndpointUrl"].as_str().unwrap_or_default().to_owned();
            // The card alone says enough.
            if let Ok(more) = probe(mcp, &url).await {
                merge(&mut found, more);
            }
            return Ok(found);
        }
    }
    let mut found = json!({
        "success": true, "method": "mcp-probe", "mcpEndpointUrl": at.as_str(), "transportType": "streamable_http",
        "authType": "none", "name": name(at),
    });
    merge(&mut found, probe(mcp, at.as_str()).await?);
    Ok(found)
}

fn merge(into: &mut Value, more: Map<String, Value>) {
    if let Some(into) = into.as_object_mut() {
        into.extend(more);
    }
}

fn from_card(card: Value, at: &Url) -> Value {
    let transport = &card["transport"];
    let older = transport["type"] == "sse" || transport["type"] == "http_sse";
    let url = transport["url"].as_str().filter(|url| !url.is_empty()).and_then(|url| at.join(url).ok());
    let kind = card["auth"]["type"].as_str().unwrap_or_default().to_lowercase();
    let has = |part: &str| kind.contains(part);
    let kind = if has("oauth") {
        "oauth2"
    } else if has("api_key") || has("apikey") || has("api-key") {
        "api_key"
    } else if has("bearer") {
        "bearer_token"
    } else {
        "none"
    };
    let about = &card["serverInfo"];
    let mut found = json!({
        "success": true, "method": "server-card",
        "name": about["name"].as_str().map_or_else(|| name(at), str::to_owned),
        "transportType": if older { "http_sse" } else { "streamable_http" },
        "mcpEndpointUrl": url.as_ref().unwrap_or(at).as_str(), "authType": kind,
    });
    if about["description"].is_string() {
        found["description"] = about["description"].clone();
    }
    found["serverCard"] = card;
    found
}

/// Says hello to a server, and asks for its tools or for how to sign in.
async fn probe(mcp: &Mcp, url: &str) -> Result<Map<String, Value>, Error> {
    let mut found = Map::new();
    match Server::open(mcp, Way::Http { url: url.to_owned(), headers: Vec::new() }, "doable-discovery").await {
        Ok(mut server) => {
            // It is a server even if it does not list them.
            let tools = server.tools().await.unwrap_or_default();
            found.insert("capabilities".into(), server.capabilities);
            found.insert("toolCount".into(), tools.len().into());
            found.insert("tools".into(), tools.into());
        }
        Err(error) if matches!(error.status, Some(401 | 403)) => {
            found.insert("authType".into(), "oauth2".into());
            if error.status == Some(401) {
                let wanted = error.wanted.unwrap_or_default();
                found.insert("oauthMetadata".into(), sign_in(mcp, url, &wanted).await.into());
            }
        }
        Err(error) => return Err(error),
    }
    Ok(found)
}

/// `name="value"` in what a server wants.
fn quoted<'a>(wanted: &'a str, name: &str) -> Option<&'a str> {
    let (_, rest) = wanted.split_once(&format!("{name}=\""))?;
    rest.split_once('"').map(|(value, _)| value).filter(|value| !value.is_empty())
}

/// Finds where to sign in, by RFC 9728 and RFC 8414.
async fn sign_in(mcp: &Mcp, url: &str, wanted: &str) -> Map<String, Value> {
    let mut found = Map::new();
    let Ok(at) = Url::parse(url) else { return found };
    let host = at.origin().ascii_serialization();
    let of_path = |kind: &str, host: &str, path: &str| {
        let path = path.trim_end_matches('/');
        let mut urls = vec![format!("{host}/.well-known/{kind}{path}")];
        urls.extend((!path.is_empty()).then(|| format!("{host}/.well-known/{kind}")));
        urls
    };
    let about = match quoted(wanted, "resource_metadata") {
        Some(url) => vec![url.to_owned()],
        None => of_path("oauth-protected-resource", &host, at.path()),
    };
    found.insert("resourceMetadataUrl".into(), about.last().cloned().into());
    found.insert("resource".into(), url.into());
    let mut issuer = None;
    for url in about {
        let Some(known) = document(mcp, &url, DISCOVERY_TIMEOUT).await else { continue };
        issuer = known["authorization_servers"][0].as_str().map(str::to_owned);
        if known["resource"].is_string() {
            found.insert("resource".into(), known["resource"].clone());
        }
        if known["scopes_supported"].is_array() {
            found.insert("scopesSupported".into(), known["scopes_supported"].clone());
        }
        found.insert("resourceMetadataUrl".into(), url.into());
        break;
    }
    // Some name it there, and older ones are it themselves.
    let realm = quoted(wanted, "realm").filter(|realm| Url::parse(realm).is_ok());
    let issuer = issuer.or_else(|| realm.map(str::to_owned)).unwrap_or_else(|| host.clone());
    let Ok(server) = Url::parse(&issuer) else { return found };
    let base = server.origin().ascii_serialization();
    let mut urls = of_path("oauth-authorization-server", &base, server.path());
    urls.extend(["oauth-authorization-server", "openid-configuration"].map(|kind| {
        format!("{}/.well-known/{kind}", issuer.trim_end_matches('/'))
    }));
    urls.dedup();
    for url in urls {
        let Some(known) = document(mcp, &url, DISCOVERY_TIMEOUT).await else { continue };
        for (name, ours) in [
            ("authorization_endpoint", "authorizationEndpoint"),
            ("token_endpoint", "tokenEndpoint"),
            ("revocation_endpoint", "revocationEndpoint"),
            ("registration_endpoint", "registrationEndpoint"),
            ("jwks_uri", "jwksUri"),
        ] {
            if known[name].is_string() {
                found.insert(ours.into(), known[name].clone());
            }
        }
        // What the server itself needs comes before everything that there is.
        for (name, ours) in [
            ("scopes_supported", "scopesSupported"),
            ("grant_types_supported", "grantTypesSupported"),
            ("code_challenge_methods_supported", "codeChallengeMethodsSupported"),
        ] {
            if known[name].is_array() && !found.contains_key(ours) {
                found.insert(ours.into(), known[name].clone());
            }
        }
        found.insert("issuer".into(), issuer.into());
        break;
    }
    found
}

/// `mcp.my-shop.example` is My Shop.
fn name(at: &Url) -> String {
    let host = at.host_str().unwrap_or_default();
    let host = ["www.", "mcp.", "api."].iter().find_map(|start| host.strip_prefix(start)).unwrap_or(host);
    let Some((name, _)) = host.rsplit_once('.') else { return host.to_owned() };
    let mut start = true;
    let capital = |letter: char| {
        let shown = if start { letter.to_ascii_uppercase() } else { letter };
        start = !letter.is_alphanumeric();
        shown
    };
    name.replace(['-', '_'], " ").chars().map(capital).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn servers_get_a_name() {
        let named = |url: &str| name(&Url::parse(url).unwrap());
        assert_eq!(named("https://mcp.my-shop.example/mcp"), "My Shop");
        assert_eq!(named("https://api.a.b.example"), "A.B");
        assert_eq!(named("http://localhost:1/"), "localhost");
    }

    #[test]
    fn what_a_server_wants() {
        let wanted = r#"Bearer realm="https://a.example", resource_metadata="https://b.example/x""#;
        assert_eq!(quoted(wanted, "resource_metadata"), Some("https://b.example/x"));
        assert_eq!(quoted(wanted, "realm"), Some("https://a.example"));
        assert_eq!(quoted("Bearer", "realm"), None);
    }
}
