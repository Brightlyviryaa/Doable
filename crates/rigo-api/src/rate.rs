//! Limits how many requests a client may make: of all routes when `RATE_LIMIT_MAX`
//! is set, for which Node counts the routes it still has on its own, and of those
//! with which someone could guess a password.

use std::{
    collections::HashMap,
    env::var,
    net::SocketAddr,
    time::{Duration, Instant},
};

use axum::{
    extract::{ConnectInfo, Request},
    http::{HeaderMap, HeaderValue, header},
};
use parking_lot::Mutex;

use crate::limits::MAX_RATE_KEYS;

pub struct Limiter {
    window: Duration,
    max: u32,
    /// Requests of each client, and when to start over.
    seen: Mutex<HashMap<String, (u32, Instant)>>,
}

pub enum Budget {
    Free,
    Left { max: u32, left: u32, window: Duration },
    Spent(Duration),
}

/// Where a request comes from. Clients can write anything in X-Forwarded-For, so
/// it is not used.
pub fn address(request: &Request) -> String {
    let text = |name: &str| {
        request.headers().get(name).and_then(|value| value.to_str().ok()).map(str::trim).filter(|text| !text.is_empty())
    };
    if let Some(address) = text("cf-connecting-ip").or_else(|| text("x-real-ip")) {
        return address.to_owned();
    }
    let socket = request.extensions().get::<ConnectInfo<SocketAddr>>();
    socket.map_or_else(|| "unknown".into(), |ConnectInfo(address)| address.ip().to_string())
}

/// Whether nothing is limited, for tests.
pub fn is_off() -> bool {
    matches!(&*var("RATE_LIMIT_DISABLED").unwrap_or_default().to_lowercase(), "true" | "1" | "yes")
}

impl Limiter {
    pub fn from_env() -> Option<Self> {
        let number = |name: &str| var(name).ok().and_then(|value| value.trim().parse().ok());
        if is_off() {
            return None;
        }
        let max = number("RATE_LIMIT_MAX").and_then(|max: i64| u32::try_from(max).ok()).filter(|max| *max > 0)?;
        let window = Duration::from_millis(number("RATE_LIMIT_WINDOW_MS").unwrap_or(60_000).max(1) as u64);
        Some(Self::new(max, window))
    }

    pub fn new(max: u32, window: Duration) -> Self {
        Self { window, max, seen: Mutex::default() }
    }

    pub fn count(&self, headers: &HeaderMap, request: &Request, production: bool) -> Budget {
        let text = |name: &str| headers.get(name).and_then(|value| value.to_str().ok()).unwrap_or_default();
        let forwarded = text("x-forwarded-for").split(',').next().unwrap_or_default().trim();
        let real = text("x-real-ip");
        let local = matches!(forwarded, "127.0.0.1" | "::1" | "localhost") || matches!(real, "127.0.0.1" | "::1");
        if local || (!production && forwarded.is_empty() && real.is_empty()) {
            return Budget::Free;
        }
        let key = match headers.get(header::AUTHORIZATION).map(HeaderValue::as_bytes) {
            Some(token) if !token.is_empty() => format!("{:?}", &token[token.len().saturating_sub(16)..]),
            _ => address(request),
        };
        self.take(key, Instant::now())
    }

    pub fn take(&self, key: String, now: Instant) -> Budget {
        self.take_of(key, self.max, now)
    }

    /// For a client with a limit of its own.
    pub fn take_of(&self, key: String, max: u32, now: Instant) -> Budget {
        let mut seen = self.seen.lock();
        if seen.len() >= MAX_RATE_KEYS && !seen.contains_key(&key) {
            seen.retain(|_, (_, end)| *end > now);
            if seen.len() >= MAX_RATE_KEYS {
                // Somebody is making up clients; starting over is cheaper than
                // remembering them.
                seen.clear();
            }
        }
        let (count, end) = seen.entry(key).or_insert((0, now + self.window));
        if *end <= now {
            (*count, *end) = (0, now + self.window);
        }
        *count = count.saturating_add(1);
        if *count > max {
            return Budget::Spent(*end - now);
        }
        Budget::Left { max, left: max - *count, window: self.window }
    }
}

impl Budget {
    pub fn headers(&self, headers: &mut HeaderMap) {
        let mut set = |name: &'static str, value: u64| {
            headers.insert(name, value.into());
        };
        let seconds = |time: &Duration| time.as_millis().div_ceil(1000) as u64;
        match self {
            Self::Free => {}
            Self::Left { max, left, window } => {
                set("x-ratelimit-limit", (*max).into());
                set("x-ratelimit-remaining", (*left).into());
                set("x-ratelimit-reset", seconds(window));
            }
            Self::Spent(wait) => {
                set("x-ratelimit-remaining", 0);
                set("retry-after", seconds(wait));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clients_start_over_after_the_window() {
        let limiter = Limiter::new(2, Duration::from_secs(60));
        let now = Instant::now();
        let spent = |key: &str, now| matches!(limiter.take(key.into(), now), Budget::Spent(_));
        assert_eq!([(); 3].map(|()| spent("a", now)), [false, false, true]);
        assert!(!spent("b", now));
        assert!(!spent("a", now + Duration::from_secs(60)));
    }

    #[test]
    fn memory_is_bounded() {
        let limiter = Limiter::new(2, Duration::from_secs(60));
        let now = Instant::now();
        for client in 0..MAX_RATE_KEYS * 2 + 7 {
            limiter.take(client.to_string(), now);
        }
        assert!(limiter.seen.lock().len() <= MAX_RATE_KEYS);
    }
}
