//! How a vendor's stand-in fails, as the vendor does: [`Failing`] configures it, and
//! [`Failures`] draws each failure from the simulation's seed and counts what it did ([`Failed`]).

use std::cell::Cell;
use std::time::Duration;

use rand::rngs::StdRng;
use rand::{RngExt as _, SeedableRng as _};

/// How a vendor's stand-in fails. By default it does not.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Failing {
    /// The chance, in percent, that a request is refused before the vendor reads it: limited by
    /// its rate, or unavailable. A request within a rate limit's window is limited again. Where
    /// it is not zero, one of the first five requests is refused.
    pub refused: u8,
    /// The most items a page of a listing holds. Zero lists every item on one page.
    pub page: usize,
    /// The number of polls for which a Compute Engine operation is `RUNNING` before it is
    /// `DONE`.
    pub running: u32,
    /// The chance, in percent, that the vendor acts on a request that is not a read and its
    /// answer is lost on the way back: the client receives `502 Bad Gateway`, as from a proxy in
    /// front of the vendor. Where it is not zero, the answer to one of the first two such
    /// requests is lost.
    pub lost: u8,
}

impl Failing {
    /// Returns failures drawn from `seed`: 5 to 15 percent of requests refused, pages of one or
    /// two items, and operations running for one to three polls.
    #[must_use]
    pub fn drawn(seed: u64) -> Failing {
        let mut random = StdRng::seed_from_u64(seed ^ 0x0066_6169_6c69_6e67);
        Failing {
            refused: random.random_range(5..=15),
            page: random.random_range(1..=2),
            running: random.random_range(1..=3),
            lost: 0,
        }
    }
}

/// What a stand-in's failures did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Failed {
    /// The requests refused.
    pub refused: u32,
    /// The pages of listings that another page followed.
    pub paged: u32,
    /// The polls answered `RUNNING`.
    pub running: u32,
    /// The answers lost after the vendor acted.
    pub lost: u32,
}

/// How a request is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// The rate is limited for `after`, the time a client is told to wait. A vendor that limits
    /// with `403 Forbidden` as well as `429 Too Many Requests` answers `forbidden` with the former.
    Limited { after: Duration, forbidden: bool },
    /// The service is unavailable (`503 Service Unavailable`).
    Unavailable,
}

impl Refusal {
    /// Returns the whole seconds of `after` for a `Retry-After` header, at least one.
    pub(crate) fn seconds(after: Duration) -> u64 {
        after.as_secs() + u64::from(after.subsec_nanos() > 0)
    }
}

/// The failures of one stand-in: how it fails, the seeded draws, the requests left before one
/// that is refused for certain and before one whose answer is lost for certain, the end of the
/// rate limit's window, and what it did.
#[derive(Debug)]
pub(crate) struct Failures {
    failing: Failing,
    random: StdRng,
    before: Option<u32>,
    losing: Option<u32>,
    limited: Option<Duration>,
    refused: Cell<u32>,
    paged: Cell<u32>,
    running: Cell<u32>,
    lost: Cell<u32>,
}

impl Default for Failures {
    fn default() -> Failures {
        Failures::new(0, "")
    }
}

impl Failures {
    /// Returns the failures of the stand-in of `vendor`, which fails as [`Failing::default`]
    /// until it is set, and draws from `seed`.
    pub(crate) fn new(seed: u64, vendor: &str) -> Failures {
        let vendor = vendor
            .bytes()
            .fold(0_u64, |hash, byte| hash.rotate_left(8) ^ u64::from(byte));
        Failures {
            failing: Failing::default(),
            random: StdRng::seed_from_u64(seed ^ vendor),
            before: None,
            losing: None,
            limited: None,
            refused: Cell::default(),
            paged: Cell::default(),
            running: Cell::default(),
            lost: Cell::default(),
        }
    }

    /// Sets how the stand-in fails from now on.
    pub(crate) fn set(&mut self, failing: Failing) {
        self.failing = failing;
        self.before = (failing.refused > 0).then(|| self.random.random_range(0..5));
        self.losing = (failing.lost > 0).then(|| self.random.random_range(0..2));
    }

    /// Returns what the failures did.
    pub(crate) fn failed(&self) -> Failed {
        Failed {
            refused: self.refused.get(),
            paged: self.paged.get(),
            running: self.running.get(),
            lost: self.lost.get(),
        }
    }

    /// Returns how a request at `now`, measured from the Unix epoch, is refused, or `None` if it
    /// is not. Within a rate limit's window it is limited again, for the rest of the window.
    pub(crate) fn refusal(&mut self, now: Duration) -> Option<Refusal> {
        let certain = self.before == Some(0);
        self.before = self.before.and_then(|before| before.checked_sub(1));
        let drawn = self.random.random_range(0..100) < self.failing.refused;
        let refusal = match self.limited.filter(|until| now < *until) {
            Some(until) => Refusal::Limited {
                after: until - now,
                forbidden: self.random.random_bool(0.5),
            },
            None if certain || drawn => {
                if self.random.random_bool(0.5) {
                    Refusal::Unavailable
                } else {
                    let after = Duration::from_millis(self.random.random_range(500..=3_000));
                    self.limited = Some(now + after);
                    Refusal::Limited {
                        after,
                        forbidden: self.random.random_bool(0.5),
                    }
                }
            }
            None => return None,
        };
        self.refused.set(self.refused.get() + 1);
        Some(refusal)
    }

    /// Returns the most items a page holds: [`usize::MAX`] unless pages are limited.
    pub(crate) fn size(&self) -> usize {
        match self.failing.page {
            0 => usize::MAX,
            size => size,
        }
    }

    /// Returns the items of `items` on the page that begins at the index `from`, and the index
    /// of the next page if another follows. Every item from `from` is on the page unless pages
    /// are limited.
    pub(crate) fn page<T>(&self, items: Vec<T>, from: usize) -> (Vec<T>, Option<usize>) {
        let size = self.size();
        let end = from.saturating_add(size);
        let next = (end < items.len()).then_some(end);
        if next.is_some() {
            self.paged.set(self.paged.get() + 1);
        }
        let page = items.into_iter().skip(from).take(size).collect();
        (page, next)
    }

    /// Returns whether the answer to a request the vendor acted on, which a read is not if
    /// `read`, is lost on the way back, and counts it if it is.
    pub(crate) fn lost(&mut self, read: bool) -> bool {
        if read || self.failing.lost == 0 {
            return false;
        }
        let certain = self.losing == Some(0);
        self.losing = self.losing.and_then(|losing| losing.checked_sub(1));
        let lost = certain || self.random.random_range(0..100) < self.failing.lost;
        if lost {
            self.lost.set(self.lost.get() + 1);
        }
        lost
    }

    /// Returns the number of polls for which an operation started now is `RUNNING`.
    pub(crate) fn polls(&self) -> u32 {
        self.failing.running
    }

    /// Counts a poll answered `RUNNING`.
    pub(crate) fn polled(&self) {
        self.running.set(self.running.get() + 1);
    }
}
