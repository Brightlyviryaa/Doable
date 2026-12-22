//! For admins of the platform: one DNS record that covers all published sites,
//! so that publishing needs none of its own.

use std::sync::LazyLock;

use axum::extract::State;
use serde_json::{Value, json};

use crate::{
    Shared,
    cloudflare::{Certificates, Change, NoZone, Zone, save_token, set_setting, setting, token},
    http::{Answer, Failure, Json, PlatformAdmin, answer, refuse},
    zod::{self, Rule, Schema, object, text},
};

const NAME: &str = "dns_wildcard_hostname";

fn is_wildcard(name: &str) -> bool {
    let inside = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '-');
    name.strip_prefix("*.").is_some_and(|rest| !rest.is_empty() && rest.chars().all(inside))
}

static SET: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("wildcardHostname", text().rule(Rule::Pattern(is_wildcard, "Invalid")).optional()),
        // Not every token may ask whether there are such certificates.
        ("acmOverride", Schema::Bool.optional()),
    ])
});

static REMOVE: LazyLock<Schema> =
    LazyLock::new(|| object([("hostname", text().rule(Rule::Pattern(is_wildcard, "Invalid")))]));

static TOKEN: LazyLock<Schema> = LazyLock::new(|| object([("token", text().min(20))]));

fn refused<T>(error: impl Into<Value>, reason: &str) -> Result<T, Failure> {
    refuse(400, json!({ "error": error.into(), "reason": reason }))
}

fn read(body: Json, schema: &Schema, usage: &str) -> Result<Value, Failure> {
    let Ok(body) = body.value() else { return refused(usage, "invalid-body") };
    schema.parse(&body).or_else(|issues| refused(zod::flatten(&issues), "invalid-body"))
}

fn is_inside(name: &str, zone: &str) -> bool {
    let name = name.trim_start_matches("*.");
    name == zone || name.strip_suffix(zone).is_some_and(|rest| rest.ends_with('.'))
}

struct Look {
    token: Option<String>,
    zone: Result<Zone, NoZone>,
    /// `ok`, or why it cannot be done.
    reason: &'static str,
    /// What the website shows.
    shown: Value,
}

async fn look(app: &Shared) -> Result<Look, Failure> {
    let cloudflare = &app.cloudflare;
    let token = token(app).await?.text;
    let domain = cloudflare.domain.as_str();
    let depth = if domain.is_empty() { 0 } else { domain.split('.').count() };
    let usual = if domain.is_empty() { String::new() } else { format!("*.{domain}") };
    let chosen = setting(app, NAME).await?.filter(|name| name.starts_with("*."));
    let name = chosen.as_ref().unwrap_or(&usual);
    let target = async {
        if name.is_empty() { None } else { cloudflare.target(token.as_deref(), name).await }
    };
    let (zone, all, target) =
        tokio::join!(cloudflare.zone(token.as_deref()), cloudflare.wildcards(token.as_deref()), target);
    let many = zone.as_ref().is_ok_and(|zone| zone.certificates == Certificates::Enabled);

    let (reason, message) = match &zone {
        _ if domain.is_empty() => {
            ("no-publish-domain", "DOABLE_DOMAIN is not set; cannot determine the wildcard to create.".to_owned())
        }
        Err(error @ NoZone::NotSetUp) => ("no-cf-creds", error.text().to_owned()),
        Err(error) => ("zone-lookup-failed", error.text().to_owned()),
        Ok(_) if cloudflare.tunnel.is_none() => (
            "no-tunnel-id",
            "CLOUDFLARED_TUNNEL_ID is not set. Run setup-server.sh after `cloudflared tunnel login` to provision a \
             tunnel."
                .to_owned(),
        ),
        // The free certificate covers one level.
        Ok(_) if depth > 2 && !many => (
            "free-plan-multilevel",
            format!(
                "Publish domain {domain} is multi-level. Free Universal SSL only covers <zone> and *.<zone>; \
                 multi-level wildcards ({usual}) require Cloudflare Advanced Certificate Manager (ACM) on this zone. \
                 Enable ACM in the Cloudflare dashboard (SSL/TLS → Edge Certificates), then return here to \
                 auto-configure."
            ),
        ),
        Ok(_) => ("ok", "Ready to auto-configure a wildcard CNAME for this zone.".to_owned()),
    };
    let known = zone.as_ref().ok();
    let shown = json!({
        "zoneName": known.map_or("", |zone| &zone.name),
        "plan": known.map_or("unknown", |zone| zone.plan),
        "acmStatus": known.map_or(Certificates::Unknown, |zone| zone.certificates).name(),
        "hasAcm": many,
        "publishDomain": domain,
        "domainDepth": depth,
        "recommendedWildcard": usual,
        "configuredWildcard": chosen,
        "existingWildcard": target.map(|target| json!({ "hostname": name, "target": target })),
        "allWildcards": all.unwrap_or_default(),
        "canAutoSetup": reason == "ok",
        "reason": reason,
        "message": message,
    });
    Ok(Look { token, zone, reason, shown })
}

pub async fn diagnostics(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    answer(200, look(&app).await?.shown)
}

pub async fn set(State(app): State<Shared>, PlatformAdmin(me): PlatformAdmin, body: Json) -> Answer {
    // Without a body, it is the usual name.
    let body = read(body.or_empty(), &SET, "")?;
    let state = look(&app).await?;
    let usual = state.shown["recommendedWildcard"].as_str().unwrap_or_default();
    let name = body["wildcardHostname"].as_str().unwrap_or(usual);
    let shown = &state.shown;
    if let Ok(Zone { name: zone, .. }) = &state.zone
        && !is_inside(name, zone)
    {
        let error = format!(
            "Wildcard {name} is not inside zone {zone}. Pick a hostname like *.{zone} or *.<sub>.{zone}."
        );
        return refuse(400, json!({ "error": error, "reason": "wildcard-out-of-zone", "diagnostics": shown }));
    }
    let insisted = state.reason == "free-plan-multilevel" && body["acmOverride"] == true;
    let Some(tunnel) = app.cloudflare.tunnel.as_ref().filter(|_| state.reason == "ok" || insisted) else {
        return refuse(400, json!({ "error": shown["message"], "reason": state.reason, "diagnostics": shown }));
    };
    let target = format!("{tunnel}.cfargotunnel.com");
    let change = match app.cloudflare.point(state.token.as_deref(), name, &target).await {
        Ok(change) => change,
        Err(error) => return refuse(502, json!({ "error": format!("Failed to create wildcard CNAME: {error}") })),
    };
    set_setting(&app, "dns_mode", "wildcard", me).await?;
    set_setting(&app, NAME, name, me).await?;
    answer(200, json!({
        "mode": "wildcard", "wildcardHostname": name, "target": target, "created": change == Change::Created,
        "updated": change == Change::Updated, "acmOverrideApplied": insisted, "diagnostics": shown,
    }))
}

pub async fn remove(State(app): State<Shared>, PlatformAdmin(me): PlatformAdmin, body: Json) -> Answer {
    let body = read(body, &REMOVE, "Request body must be JSON with {hostname:'*.foo.com'}")?;
    let name = body["hostname"].as_str().unwrap_or_default();
    let token = token(&app).await?.text;
    let zone = match app.cloudflare.zone(token.as_deref()).await {
        Ok(zone) => zone.name,
        Err(error) => return refused(error.text(), "zone-lookup-failed"),
    };
    if !is_inside(name, &zone) {
        return refused(format!("Wildcard {name} is not inside zone {zone}."), "wildcard-out-of-zone");
    }
    match app.cloudflare.remove(token.as_deref(), name).await {
        Ok(true) => {}
        Ok(false) => {
            let error = format!("No CNAME found for {name} on zone {zone}");
            return refuse(404, json!({ "error": error, "hostname": name, "reason": "not-found" }));
        }
        Err(error) => return refuse(502, json!({ "error": format!("Failed to delete wildcard CNAME: {error}") })),
    }
    if setting(&app, NAME).await?.as_deref() == Some(name) {
        set_setting(&app, NAME, "", me).await?;
    }
    answer(200, json!({ "hostname": name, "deleted": true }))
}

pub async fn read_token(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    let token = token(&app).await?;
    let known = match (&token.text, &app.cloudflare.zone) {
        (Some(text), Some(zone)) => app.cloudflare.certificates(text, zone).await != Certificates::Unknown,
        _ => false,
    };
    let text = token.text.unwrap_or_default();
    let end = text.char_indices().rev().nth(3).map_or(0, |(index, _)| index);
    answer(200, json!({
        "source": token.source, "tokenSuffix": &text[end..], "hasSslScope": known, "decryptFailed": token.unreadable,
    }))
}

/// Saves a token that may also ask about certificates.
pub async fn set_token(State(app): State<Shared>, PlatformAdmin(me): PlatformAdmin, body: Json) -> Answer {
    let body = read(body, &TOKEN, "Body must be JSON {token:'...'}")?;
    let token = body["token"].as_str().unwrap_or_default();
    if app.cloudflare.check(token).await.is_err() {
        return refused("Cloudflare rejected the token", "token-invalid");
    }
    let Some(zone) = &app.cloudflare.zone else {
        return refused("CF_ZONE_ID is not set on this server", "no-cf-creds");
    };
    let certificates = app.cloudflare.certificates(token, zone).await;
    if certificates == Certificates::Unknown {
        const ERROR: &str = "Token verified but lacks SSL/Certificates:Read on this zone — without it ACM still \
                             can't be detected, so we won't persist. Edit the token in Cloudflare and add Zone → SSL \
                             and Certificates → Read.";
        return refused(ERROR, "token-missing-ssl-scope");
    }
    if let Err(error) = save_token(&app, token, me).await {
        tracing::error!("cannot save the token of Cloudflare: {error:#}");
        return refuse(503, json!({ "error": "The token works, but it could not be saved" }));
    }
    answer(200, json!({ "persisted": true, "acmStatus": certificates.name() }))
}

pub async fn remove_token(State(app): State<Shared>, PlatformAdmin(me): PlatformAdmin) -> Answer {
    // Who did it stays known.
    set_setting(&app, "cf_api_token", "", me).await?;
    let source = if app.cloudflare.token.is_some() { "env" } else { "none" };
    answer(200, json!({ "reverted": true, "fallbackSource": source }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_other_zones_are_not_inside() {
        assert!(is_inside("*.a.example", "a.example") && is_inside("*.b.a.example", "a.example"));
        assert!(!is_inside("*.ba.example", "a.example") && !is_inside("*.example", "a.example"));
        assert!(is_wildcard("*.a.example") && !is_wildcard("*.") && !is_wildcard("*.a&b") && !is_wildcard("a.b"));
    }
}
