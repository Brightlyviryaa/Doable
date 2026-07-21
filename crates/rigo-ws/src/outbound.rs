//! The bounded send queue in front of each socket.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use axum::extract::ws::Utf8Bytes;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::limits::{MAX_QUEUED_BYTES, MAX_QUEUED_MESSAGES};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// What to do when the client cannot keep up.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Losing it would desynchronise the client: disconnect it instead.
    Required,
    /// Superseded by the next one (cursor positions): drop it.
    Latest,
}

#[derive(Clone)]
pub struct Outbound {
    pub id: u64,
    tx: mpsc::Sender<Utf8Bytes>,
    queued: Arc<AtomicUsize>,
    closed: CancellationToken,
}

pub struct OutboundQueue {
    rx: mpsc::Receiver<Utf8Bytes>,
    queued: Arc<AtomicUsize>,
}

pub fn channel(closed: CancellationToken) -> (Outbound, OutboundQueue) {
    let (tx, rx) = mpsc::channel(MAX_QUEUED_MESSAGES);
    let queued = Arc::new(AtomicUsize::new(0));
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    (
        Outbound {
            id,
            tx,
            queued: queued.clone(),
            closed,
        },
        OutboundQueue { rx, queued },
    )
}

impl Outbound {
    /// Never waits, so one slow client cannot stall a room.
    pub fn send(&self, message: Utf8Bytes, delivery: Delivery) {
        if self.closed.is_cancelled() {
            return;
        }
        let len = message.len();
        let before = self.queued.fetch_add(len, Ordering::AcqRel);
        // An oversized message may still go out when nothing else is waiting.
        let fits = before == 0 || before + len <= MAX_QUEUED_BYTES;
        if fits && self.tx.try_send(message).is_ok() {
            return;
        }
        self.queued.fetch_sub(len, Ordering::AcqRel);
        if delivery == Delivery::Required {
            self.closed.cancel();
        }
    }

    pub fn close(&self) {
        self.closed.cancel();
    }

    pub fn queued_bytes(&self) -> usize {
        self.queued.load(Ordering::Acquire)
    }
}

impl OutboundQueue {
    pub async fn recv(&mut self) -> Option<Utf8Bytes> {
        self.rx.recv().await
    }

    /// Call once the message has left for the socket.
    pub fn sent(&self, len: usize) {
        self.queued.fetch_sub(len, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_client_that_stops_reading_is_disconnected() {
        let closed = CancellationToken::new();
        let (out, _queue) = channel(closed.clone());
        for _ in 0..MAX_QUEUED_MESSAGES {
            out.send("x".into(), Delivery::Required);
        }
        assert!(!closed.is_cancelled());
        out.send("x".into(), Delivery::Latest);
        assert!(!closed.is_cancelled(), "a cursor update is just dropped");
        assert_eq!(out.queued_bytes(), MAX_QUEUED_MESSAGES);
        out.send("x".into(), Delivery::Required);
        assert!(closed.is_cancelled());
    }

    #[tokio::test]
    async fn queued_bytes_are_capped_and_returned() {
        let closed = CancellationToken::new();
        let (out, mut queue) = channel(closed.clone());
        let big: Utf8Bytes = "x".repeat(MAX_QUEUED_BYTES / 2 + 1).into();
        out.send(big.clone(), Delivery::Latest);
        out.send(big.clone(), Delivery::Latest);
        assert_eq!(out.queued_bytes(), big.len());
        let got = queue.recv().await.unwrap();
        queue.sent(got.len());
        assert_eq!(out.queued_bytes(), 0);
    }
}
