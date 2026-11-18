//! [`Offset`]: a record's place in the log.

use std::fmt;

use serde::{Deserialize, Serialize};

/// A record's place in the log: one sequence across every topic, from zero, the default. Each
/// topic holds the offsets of its own records, so a topic's offsets have gaps, and records of
/// several topics interleave in one order.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct Offset(u64);

impl Offset {
    /// Returns the offset after this one.
    ///
    /// # Panics
    ///
    /// Panics past 2^64 records.
    #[must_use]
    pub(crate) fn next(self) -> Offset {
        Offset(
            self.0
                .checked_add(1)
                .expect("the log holds fewer than 2^64 records"),
        )
    }

    /// Returns the offset before this one, or `None` at the first.
    pub(crate) fn previous(self) -> Option<Offset> {
        self.0.checked_sub(1).map(Offset)
    }

    /// Returns the offset as a store key: its big-endian bytes, which order as the offsets do.
    #[cfg(feature = "server")]
    pub(crate) fn to_key(self) -> [u8; 8] {
        self.0.to_be_bytes()
    }

    /// Returns the offset a store key holds.
    #[cfg(feature = "server")]
    pub(crate) fn from_key(key: &[u8]) -> Option<Offset> {
        key.try_into().ok().map(u64::from_be_bytes).map(Offset)
    }
}

impl From<u64> for Offset {
    fn from(offset: u64) -> Self {
        Offset(offset)
    }
}

impl From<Offset> for u64 {
    fn from(offset: Offset) -> Self {
        offset.0
    }
}

impl fmt::Display for Offset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}
