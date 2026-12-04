use std::time::Duration;

/// Waits that start at the first and double up to the longest, without end.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
///
/// use identity::Backoff;
///
/// let mut waits = Backoff::new(Duration::from_secs(1), Duration::from_secs(3));
/// let next: Vec<_> = (0..3).map(|_| waits.next().as_secs()).collect();
/// assert_eq!(next, [1, 2, 3]);
/// waits.reset();
/// assert_eq!(waits.next(), Duration::from_secs(1));
/// ```
#[derive(Debug, Clone, Copy)]
pub struct Backoff {
    first: Duration,
    longest: Duration,
    wait: Duration,
}

impl Backoff {
    /// Returns the waits from `first`, doubling up to `longest`.
    #[must_use]
    pub const fn new(first: Duration, longest: Duration) -> Self {
        Backoff {
            first,
            longest,
            wait: first,
        }
    }

    /// Returns the next wait.
    #[expect(
        clippy::should_implement_trait,
        reason = "the waits have no end, so the next is a wait and never `None`"
    )]
    pub fn next(&mut self) -> Duration {
        let wait = self.wait;
        self.wait = wait.saturating_mul(2).min(self.longest);
        wait
    }

    /// Starts the waits again from the first.
    pub fn reset(&mut self) {
        self.wait = self.first;
    }
}
