//! The daemon's backoff: every task loop — the index fold, the builder, the
//! converge — runs as rounds of dial-and-follow, and this is the wait between
//! them. A round that held for a while resets to the minimum; one that exited
//! at once doubles toward the maximum, so a dead log costs a slow retry rather
//! than a hot loop, and a recovered one is rejoined promptly.

use std::time::Duration;

/// The first wait after a round that exited early.
const MIN_BACKOFF: Duration = Duration::from_secs(5);

/// The longest wait between rounds, however long the outage.
const MAX_BACKOFF: Duration = Duration::from_mins(5);

/// A round that held this long was doing real work: its exit starts the
/// backoff over from the minimum.
const HELD: Duration = Duration::from_mins(1);

/// The wait a task loop takes between rounds.
#[derive(Debug)]
pub(crate) struct Backoff {
    wait: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self::new()
    }
}

impl Backoff {
    /// Returns the backoff a fresh task loop starts on.
    pub(crate) fn new() -> Self {
        Self { wait: MIN_BACKOFF }
    }

    /// Returns the wait before the next round, given how long the last one
    /// held.
    pub(crate) fn after(&mut self, held: Duration) -> Duration {
        if held >= HELD {
            self.wait = MIN_BACKOFF;
        }
        let wait = self.wait;
        self.wait = MAX_BACKOFF.min(wait * 2);
        wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Early exits double the wait to the maximum; one held round resets it.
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
