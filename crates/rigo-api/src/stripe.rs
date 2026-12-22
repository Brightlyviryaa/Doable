//! Payments through Stripe: <https://docs.stripe.com/api>.

use aws_lc_rs::hmac::{HMAC_SHA256, Key, verify};
use chrono::Utc;
use reqwest::{Client, Method, StatusCode};
use serde_json::Value;

use crate::{http::Failure, limits::PAYMENT_TIMEOUT};

/// What the answers look like depends on this.
const VERSION: &str = "2026-02-25.clover";
/// How old a signature may be, in seconds.
const TOLERANCE: i64 = 300;

pub struct Stripe {
    client: Client,
    url: String,
    key: String,
    secret: String,
    /// Each with the plan and the interval it is for.
    prices: Vec<(&'static str, &'static str, String)>,
}

impl Stripe {
    /// Prices that are not set up are empty.
    pub fn new(
        url: &str,
        key: String,
        secret: String,
        prices: Vec<(&'static str, &'static str, String)>,
    ) -> Result<Self, reqwest::Error> {
        let client = Client::builder().timeout(PAYMENT_TIMEOUT).build()?;
        let prices = prices.into_iter().filter(|(.., price)| !price.is_empty()).collect();
        Ok(Self { client, url: url.into(), key, secret, prices })
    }

    pub fn price(&self, plan: &str, interval: &str) -> Option<&str> {
        let mut prices = self.prices.iter();
        prices.find(|price| price.0 == plan && price.1 == interval).map(|(.., price)| price.as_str())
    }

    pub fn plan(&self, price: &str) -> Option<&'static str> {
        self.prices.iter().find(|(.., known)| known == price).map(|(plan, ..)| *plan)
    }

    /// `None` when there is no such thing at Stripe.
    pub async fn send(&self, method: Method, path: &str, form: &[(&str, &str)]) -> Result<Option<Value>, Failure> {
        let request = self.client.request(method, format!("{}/v1/{path}", self.url));
        let request = request.bearer_auth(&self.key).header("stripe-version", VERSION).form(form);
        let response = request.send().await?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let body: Value = response.json().await?;
        if !status.is_success() {
            let reason = body["error"]["message"].as_str().unwrap_or("no reason given");
            return Err(Failure::Internal(format!("Stripe answered {status} to {path}: {reason}")));
        }
        Ok(Some(body))
    }

    /// Whether an event was sent by Stripe, and lately.
    pub fn signed(&self, header: &str, body: &[u8]) -> bool {
        self.signed_at(header, body, Utc::now().timestamp())
    }

    fn signed_at(&self, header: &str, body: &[u8], now: i64) -> bool {
        let parts = || header.split(',').filter_map(|part| part.split_once('='));
        let Some((_, time)) = parts().find(|(name, _)| *name == "t") else { return false };
        // Without a secret, anyone could sign.
        if self.secret.is_empty() || !time.parse::<i64>().is_ok_and(|time| now.abs_diff(time) <= TOLERANCE as u64) {
            return false;
        }
        let key = Key::new(HMAC_SHA256, self.secret.as_bytes());
        let signed = [time.as_bytes(), b".", body].concat();
        let mut signatures = parts().filter(|(name, _)| *name == "v1").filter_map(|(_, sum)| hex::decode(sum).ok());
        signatures.any(|sum| verify(&key, &signed, &sum).is_ok())
    }
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::hmac::sign;

    use super::*;

    #[test]
    fn signatures() {
        let stripe = |secret: &str| Stripe::new("", String::new(), secret.into(), Vec::new()).unwrap();
        let header = |secret: &str| {
            let sum = sign(&Key::new(HMAC_SHA256, secret.as_bytes()), b"1000.{}");
            format!("t=1000,v1=00,v1={},v0=1", hex::encode(sum))
        };
        assert!(stripe("whsec").signed_at(&header("whsec"), b"{}", 1200));
        assert!(!stripe("whsec").signed_at(&header("whsec"), b"{}", 1400));
        assert!(!stripe("whsec").signed_at(&header("whsec"), b"{ }", 1000));
        assert!(!stripe("whsec").signed_at(&header("other"), b"{}", 1000));
        assert!(!stripe("").signed_at(&header(""), b"{}", 1000));
        assert!(!stripe("whsec").signed_at("v1=00", b"{}", 1000));
    }
}
