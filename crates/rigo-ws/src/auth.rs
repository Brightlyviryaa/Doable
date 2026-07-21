//! Access tokens, origins and the internal secret.

use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode};
use serde::Deserialize;
use subtle::ConstantTimeEq;

#[derive(Deserialize)]
struct Claims {
    sub: String,
    email: String,
    display_name: Option<String>,
    purpose: Option<String>,
}

pub struct Identity {
    pub user_id: String,
    pub name: Option<String>,
}

pub struct Tokens {
    key: DecodingKey,
    validation: Validation,
}

impl Tokens {
    pub fn new(secret: &str, issuer: &str) -> Result<Self, jsonwebtoken::errors::Error> {
        let mut validation = Validation::new(Algorithm::HS256);
        validation.set_issuer(&[issuer]);
        validation.set_required_spec_claims(&["exp", "iss", "sub"]);
        validation.leeway = 0;
        validation.validate_nbf = true;
        Ok(Self {
            key: DecodingKey::from_secret(secret.as_bytes())?,
            validation,
        })
    }

    pub fn verify(&self, token: &str) -> Option<Identity> {
        let claims = decode::<Claims>(token, &self.key, &self.validation)
            .ok()?
            .claims;
        // Single-purpose tokens, such as the one issued before the MFA step,
        // share the key and issuer but are not access tokens.
        if claims.purpose.is_some() || claims.sub.is_empty() || claims.email.is_empty() {
            return None;
        }
        let name = claims
            .display_name
            .or_else(|| claims.email.split('@').next().map(str::to_owned));
        Some(Identity {
            user_id: claims.sub,
            name,
        })
    }
}

pub fn secret_matches(given: Option<&[u8]>, expected: &str) -> bool {
    given.is_some_and(|given| given.ct_eq(expected.as_bytes()).into())
}

/// Stops other sites from opening a socket with a visitor's credentials.
pub fn origin_allowed(origin: Option<&str>, allowed: &[String], production: bool) -> bool {
    // Browsers always send Origin on an upgrade; its absence means a tool.
    let Some(origin) = origin else { return true };
    if allowed.iter().any(|a| a == origin) {
        return true;
    }
    if !allowed.is_empty() || production {
        return false;
    }
    let Some(host) = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
    else {
        return false;
    };
    let (name, port) = host.split_once(':').unwrap_or((host, "0"));
    matches!(name, "localhost" | "127.0.0.1")
        && !port.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use jsonwebtoken::{EncodingKey, Header, encode};
    use serde_json::{Value, json};

    fn sign(alg: Algorithm, key: &str, extra: Value) -> String {
        let mut claims = json!({
            "sub": "u1", "email": "ani@example.com", "iss": "doable",
            "exp": chrono::Utc::now().timestamp() + 60,
        });
        claims
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let key = EncodingKey::from_secret(key.as_bytes()).unwrap();
        encode(&Header::new(alg), &claims, &key).unwrap()
    }

    #[test]
    fn only_real_access_tokens_are_accepted() {
        let tokens = Tokens::new("k", "doable").unwrap();
        let ok = |t: &str| tokens.verify(t).is_some();
        let good = tokens
            .verify(&sign(Algorithm::HS256, "k", json!({})))
            .unwrap();
        assert_eq!(
            (good.user_id.as_str(), good.name.as_deref()),
            ("u1", Some("ani"))
        );
        assert!(!ok(&sign(
            Algorithm::HS256,
            "k",
            json!({ "purpose": "mfa_challenge" })
        )));
        assert!(!ok(&sign(Algorithm::HS256, "other", json!({}))));
        assert!(!ok(&sign(Algorithm::HS384, "k", json!({}))));
        assert!(!ok(&sign(Algorithm::HS256, "k", json!({ "iss": "x" }))));
        assert!(!ok(&sign(Algorithm::HS256, "k", json!({ "exp": 1 }))));
        assert!(!ok("nonsense"));
    }

    #[test]
    fn origins() {
        let list = ["https://app.example.com".to_owned()];
        assert!(origin_allowed(None, &list, true));
        assert!(origin_allowed(Some("https://app.example.com"), &list, true));
        assert!(!origin_allowed(Some("http://localhost:3000"), &list, false));
        assert!(origin_allowed(Some("http://localhost:3000"), &[], false));
        assert!(!origin_allowed(Some("http://localhost:3000"), &[], true));
        for bad in [
            "http://localhost.evil.example",
            "http://localhost:3000.evil.example",
            "null",
        ] {
            assert!(!origin_allowed(Some(bad), &[], false), "{bad}");
        }
    }

    #[test]
    fn internal_secret() {
        assert!(secret_matches(Some(b"s"), "s"));
        assert!(!secret_matches(Some(b"x"), "s"));
        assert!(!secret_matches(None, "s"));
    }
}
