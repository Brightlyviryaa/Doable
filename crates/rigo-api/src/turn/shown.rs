//! What a turn shows. Browsers follow it from any point, also after they were away.

use std::{
    collections::VecDeque,
    sync::Arc,
};

use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::limits::{MAX_SHOWN, MAX_SHOWN_EVENTS};

#[derive(Default)]
struct Kept {
    events: VecDeque<Arc<str>>,
    size: usize,
    /// The number of the first one that is still here.
    first: u64,
}

pub struct Shown {
    kept: Mutex<Kept>,
    /// How many there were, and whether that is all.
    count: watch::Sender<(u64, bool)>,
}

impl Default for Shown {
    fn default() -> Self {
        Self { kept: Mutex::default(), count: watch::Sender::new((0, false)) }
    }
}

impl Shown {
    pub fn push(&self, kind: &str, data: &Value) {
        let event: Arc<str> = json!({ "type": kind, "data": data }).to_string().into();
        let mut kept = self.kept.lock();
        kept.size += event.len();
        kept.events.push_back(event);
        // One that is too large alone is still shown.
        while kept.events.len() > 1 && (kept.size > MAX_SHOWN || kept.events.len() > MAX_SHOWN_EVENTS) {
            kept.size -= kept.events.pop_front().map_or(0, |event| event.len());
            kept.first += 1;
        }
        let count = kept.first + kept.events.len() as u64;
        self.count.send_modify(|now| now.0 = count);
    }

    pub fn finish(&self) {
        self.count.send_modify(|now| now.1 = true);
    }

    pub fn is_finished(&self) -> bool {
        self.count.borrow().1
    }

    /// What comes after an event, which are counted from 1.
    pub fn follow(self: &Arc<Self>, after: u64) -> Follower {
        Follower { count: self.count.subscribe(), shown: self.clone(), next: after }
    }

    /// Waits for the end.
    pub async fn ended(&self) {
        let _ = self.count.subscribe().wait_for(|now| now.1).await;
    }
}

pub struct Follower {
    shown: Arc<Shown>,
    count: watch::Receiver<(u64, bool)>,
    next: u64,
}

impl Follower {
    /// The next event with its number, or nothing after the last. May be dropped
    /// while it waits.
    pub async fn next(&mut self) -> Option<(u64, Arc<str>)> {
        loop {
            let ended = self.count.borrow_and_update().1;
            {
                let kept = self.shown.kept.lock();
                // It read too slowly, and has missed some.
                self.next = self.next.max(kept.first);
                if let Some(event) = kept.events.get((self.next - kept.first) as usize) {
                    self.next += 1;
                    return Some((self.next, event.clone()));
                }
            }
            if ended || self.count.changed().await.is_err() {
                return None;
            }
        }
    }
}

/// The event, with its number in it.
pub fn numbered(number: u64, event: &str) -> String {
    format!("{},\"seq\":{number}}}", &event[..event.len() - 1])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn browsers_follow_from_any_point() {
        let shown = Arc::new(Shown::default());
        shown.push("a", &json!("1"));
        shown.push("b", &Value::Null);
        let mut late = shown.follow(1);
        let (number, event) = late.next().await.unwrap();
        assert_eq!(numbered(number, &event), r#"{"type":"b","data":null,"seq":2}"#);
        let waiting = tokio::spawn(async move { (late.next().await, late.next().await) });
        tokio::task::yield_now().await;
        shown.push("c", &json!({}));
        shown.finish();
        let (third, end) = waiting.await.unwrap();
        assert_eq!(third.unwrap().0, 3);
        assert!(end.is_none());
        // One that waits for more than there will be.
        assert!(shown.follow(99).next().await.is_none());
    }

    #[tokio::test]
    async fn only_so_much_is_kept() {
        let shown = Arc::new(Shown::default());
        let large = json!("x".repeat(MAX_SHOWN / 4));
        for _ in 0..20 {
            shown.push("a", &large);
        }
        assert!(shown.kept.lock().size <= MAX_SHOWN);
        assert_eq!(shown.follow(0).next().await.unwrap().0, 18);
        for _ in 0..MAX_SHOWN_EVENTS * 2 {
            shown.push("b", &Value::Null);
        }
        assert_eq!(shown.kept.lock().events.len(), MAX_SHOWN_EVENTS);
    }
}
