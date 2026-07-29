//! The daemon's patience: every duty loop — the index fold, the builder,
//! the converge — runs as rounds of dial-and-follow, and this is the wait
//! between them. A round that held for a while earns the floor back; one
//! that died at once doubles toward the ceiling, so a dead log costs a slow
//! knock rather than a hot loop, and a healed one is rejoined promptly.

use std::time::Duration;

/// The first wait after a round that died young.
const FLOOR: Duration = Duration::from_secs(5);

/// The longest wait between rounds, however long the outage.
const CEIL: Duration = Duration::from_secs(5 * 60);

/// A round that held this long was doing real work: its death starts the
/// climb over from the floor.
const HELD: Duration = Duration::from_secs(60);

pub struct Backoff {
    wait: Duration,
}

impl Backoff {
    pub fn new() -> Self {
        Self { wait: FLOOR }
    }

    /// The wait before the next round, given how long the last one held.
    pub fn after(&mut self, held: Duration) -> Duration {
        if held >= HELD {
            self.wait = FLOOR;
        }
        let wait = self.wait;
        self.wait = CEIL.min(wait * 2);
        wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Young deaths climb to the ceiling; one held round resets the climb.
    #[test]
    fn young_deaths_climb_and_a_held_round_resets() {
        let mut backoff = Backoff::new();
        assert_eq!(backoff.after(Duration::ZERO), FLOOR);
        assert_eq!(backoff.after(Duration::ZERO), FLOOR * 2);
        assert_eq!(backoff.after(Duration::ZERO), FLOOR * 4);
        for _ in 0..10 {
            backoff.after(Duration::ZERO);
        }
        assert_eq!(backoff.after(Duration::ZERO), CEIL);
        assert_eq!(backoff.after(HELD), FLOOR);
        assert_eq!(backoff.after(Duration::ZERO), FLOOR * 2);
    }
}
