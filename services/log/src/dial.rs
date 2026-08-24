//! Reaching the log, and staying on it. Every task that reads the log runs as
//! rounds of dial-and-follow: a round holds a connection of its own until it
//! dies, the backoff waits the outage out, and the next round re-derives
//! everything from a fresh replay. Recovery and steady state are the same code.

use std::convert::Infallible;
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use tracing::warn;

use crate::client::Log;

/// The first wait after a round that exited early.
const MIN_BACKOFF: Duration = Duration::from_secs(5);

/// The longest wait between rounds, however long the outage.
const MAX_BACKOFF: Duration = Duration::from_mins(5);

/// A round that held this long was doing real work: its exit starts the
/// backoff over from the minimum.
const HELD: Duration = Duration::from_mins(1);

/// How a task reaches the log at the moment of use.
///
/// A connection asked for per round, so a service opens with no log standing
/// and an outage costs the asking round alone. The composing binary supplies
/// it: which hosts to try, and whether a broker sits beside this process, are
/// the binary's to know.
pub trait Dial: std::fmt::Debug + Send + Sync + 'static {
    /// Returns a handle on the log.
    ///
    /// # Errors
    ///
    /// Whatever the implementor reaches the log through refused.
    fn dial(&self) -> BoxFuture<'_, Result<Log, Box<dyn std::error::Error + Send + Sync>>>;
}

/// The wait a task takes between rounds.
///
/// A round that held for a while resets to the minimum; one that exited at
/// once doubles toward the maximum, so a dead log costs a slow retry rather
/// than a hot loop and a recovered one is rejoined promptly.
#[derive(Debug)]
struct Backoff {
    wait: Duration,
}

impl Backoff {
    /// Returns the backoff a fresh task starts on.
    fn new() -> Self {
        Self { wait: MIN_BACKOFF }
    }

    /// Returns the wait before the next round, given how long the last one
    /// held.
    fn after(&mut self, held: Duration) -> Duration {
        if held >= HELD {
            self.wait = MIN_BACKOFF;
        }
        let wait = self.wait;
        self.wait = MAX_BACKOFF.min(wait * 2);
        wait
    }
}

/// Runs `round` against a log of its own, forever.
///
/// Each round is dialed afresh and reported under `what` when it ends. A
/// round needing a second connection — a publisher the fold's tail must never
/// queue behind — dials it inside itself, where a refusal is that round's
/// failure.
///
/// The return type is the loop: a task built from this ends by panicking or
/// not at all.
pub async fn rounds<D, F, Fut, E>(dial: &D, what: &str, round: F) -> Infallible
where
    D: Dial + ?Sized,
    F: Fn(Log) -> Fut,
    Fut: Future<Output = Result<(), E>>,
    E: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let mut backoff = Backoff::new();
    loop {
        let started = Instant::now();
        match dial.dial().await {
            Ok(log) => {
                if let Err(e) = round(log).await {
                    warn!(
                        error = &*e.into() as &dyn std::error::Error,
                        "the {what} round died; re-deriving"
                    );
                }
            }
            Err(e) => warn!(
                error = &*e as &dyn std::error::Error,
                "the {what} round reached no log"
            ),
        }
        tokio::time::sleep(backoff.after(started.elapsed())).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn early_exits_back_off_and_a_held_round_resets() {
        let mut backoff = Backoff::new();
        assert_eq!(backoff.after(Duration::ZERO), MIN_BACKOFF);
        assert_eq!(backoff.after(Duration::ZERO), MIN_BACKOFF * 2);
        assert_eq!(backoff.after(Duration::ZERO), MIN_BACKOFF * 4);
        for _ in 0..10 {
            backoff.after(Duration::ZERO);
        }
        assert_eq!(backoff.after(Duration::ZERO), MAX_BACKOFF);
        assert_eq!(backoff.after(HELD), MIN_BACKOFF);
        assert_eq!(backoff.after(Duration::ZERO), MIN_BACKOFF * 2);
    }
}
