//! [`Paused`]: the clock shared by every kernel of a simulation, driven by tokio's time, which a
//! host may read skewed by an offset.

use std::time::Duration;

use wasmtime_wasi::HostWallClock;

/// A clock driven by tokio's time, which the runtime of a simulation pauses. Every kernel of a
/// simulation reads the same clock, a host's wall clock perhaps skewed ([`Paused::skewed`]).
#[derive(Debug, Clone, Copy)]
pub struct Paused {
    epoch: Duration,
    start: tokio::time::Instant,
}

impl Paused {
    /// Creates a clock whose wall clock currently reads `epoch` since the Unix epoch.
    #[must_use]
    pub fn new(epoch: Duration) -> Paused {
        Paused {
            epoch,
            start: tokio::time::Instant::now(),
        }
    }

    /// Returns this clock with its wall clock `offset` milliseconds ahead, or behind if `offset`
    /// is negative.
    #[must_use]
    pub fn skewed(self, offset: i64) -> Paused {
        let by = Duration::from_millis(offset.unsigned_abs());
        let epoch = match offset < 0 {
            true => self.epoch - by,
            false => self.epoch + by,
        };
        Paused { epoch, ..self }
    }

    /// Returns the time of its wall clock, since the Unix epoch.
    #[must_use]
    pub fn now(&self) -> Duration {
        self.epoch + self.start.elapsed()
    }
}

impl HostWallClock for Paused {
    fn resolution(&self) -> Duration {
        Duration::from_nanos(1)
    }

    fn now(&self) -> Duration {
        Paused::now(self)
    }
}
