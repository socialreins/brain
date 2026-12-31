//! Sends that a shutdown lets finish: automations, broadcasts, newsletters, webhooks and notice mails.
//! Once it starts (`stop`) no new round or run begins here, what was claimed and not started is
//! handed back for the next instance, and `drain` waits for the send in progress, so a deploy
//! does not cut one off into `interrupted`. Posts have their own (`publish::drain`), and so do
//! queued replies (`reply_jobs::drain`) and sign-in mail (`mail::drain`).
use std::{
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::Duration,
};

/// Work in progress, and whether shutdown has started.
struct Gate {
    held: AtomicUsize,
    stopped: AtomicBool,
}

static GATE: Gate = Gate::new();

/// Counted as in progress until dropped.
pub struct Held(&'static Gate);

impl Drop for Held {
    fn drop(&mut self) {
        self.0.held.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Gate {
    const fn new() -> Self {
        Self {
            held: AtomicUsize::new(0),
            stopped: AtomicBool::new(false),
        }
    }

    fn begin(&'static self) -> Option<Held> {
        // Counted before the look, so a drain that starts in between waits for this one.
        self.held.fetch_add(1, Ordering::SeqCst);
        let held = Held(self);
        (!self.stopped.load(Ordering::SeqCst)).then_some(held)
    }

    async fn drain(&self, limit: Duration) -> bool {
        let end = tokio::time::Instant::now() + limit;
        while self.held.load(Ordering::SeqCst) > 0 {
            if tokio::time::Instant::now() >= end {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        true
    }
}

/// Before a round or a run claims anything: `None` once shutdown has started, and nothing may
/// be started then. Keep what it gives until the work is settled.
pub fn begin() -> Option<Held> {
    GATE.begin()
}

/// Whether shutdown has started: a round hands back what it has not sent yet.
pub fn stopping() -> bool {
    GATE.stopped.load(Ordering::SeqCst)
}

/// Called when shutdown starts.
pub fn stop() {
    GATE.stopped.store(true, Ordering::SeqCst);
}

/// Takes `stop` back, for a test: a process never does.
#[doc(hidden)]
pub fn reopen() {
    GATE.stopped.store(false, Ordering::SeqCst);
}

/// Waits until nothing is in progress here, at most `limit`.
pub async fn drain(limit: Duration) {
    if !GATE.drain(limit).await {
        tracing::warn!("shutdown did not wait for every automation, broadcast or notice");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_stop_starts_nothing_new_and_the_drain_waits_for_what_runs() {
        static GATE: Gate = Gate::new();
        let limit = Duration::from_secs(5);
        assert!(GATE.drain(limit).await, "nothing runs");
        let held = GATE.begin().unwrap();
        GATE.stopped.store(true, Ordering::SeqCst);
        assert!(GATE.begin().is_none());
        assert!(!GATE.drain(limit).await, "one still runs");
        let ends = async move {
            tokio::time::sleep(Duration::from_secs(2)).await;
            drop(held);
        };
        let (drained, ()) = tokio::join!(GATE.drain(limit), ends);
        assert!(drained, "waited for it, and only that long");
    }
}
