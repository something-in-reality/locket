//! What the log holds and is told: [`Offset`], [`Event`], [`Put`], [`When`], [`Keep`] and
//! [`Configuration`].

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::topic::Topic;

/// A position in the log: one sequence across every topic, from zero.
///
/// A topic's offsets therefore have gaps.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct Offset(u64);

impl Offset {
    /// Returns the offset after this one.
    ///
    /// # Panics
    ///
    /// Panics past 2^64 events.
    #[must_use]
    pub fn next(self) -> Offset {
        Offset(
            self.0
                .checked_add(1)
                .expect("the log holds fewer than 2^64 events"),
        )
    }

    /// Returns the offset as a store key: its big-endian bytes, which order as the offsets do.
    pub(crate) fn to_key(self) -> [u8; 8] {
        self.0.to_be_bytes()
    }

    /// Returns the offset a store key holds.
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

/// One record of the log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    /// The topic it is on.
    pub topic: Topic,
    /// Its position in the log.
    pub offset: Offset,
    /// The key it is the value of, or `None` for an event of no key.
    pub key: Option<String>,
    /// The value; `None` removes the key.
    pub value: Option<Vec<u8>>,
    /// The host the author appended it from.
    pub host: String,
    /// Who appended it, as the kernel names them.
    pub author: String,
    /// The log's time in milliseconds since the Unix epoch, never less than the event before.
    pub time: u64,
}

/// One event to append.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Put {
    /// The topic to append to.
    pub topic: Topic,
    /// The key the event is the value of, or `None` for an event of no key.
    pub key: Option<String>,
    /// The value; `None` removes the key.
    pub value: Option<Vec<u8>>,
    /// What the key's newest event must be for the batch to be appended; only a keyed event
    /// has a condition.
    pub when: Option<When>,
}

/// What a conditional event requires of its key's newest event, as the log stood before its
/// batch. An event of no key is never a key's newest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum When {
    /// The key holds no event, or its newest removes it.
    Absent,
    /// The key's newest event is at this offset.
    At(Offset),
}

/// What a topic keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Keep {
    /// Every event.
    Every,
    /// Each key's newest event, and every event of no key: a keyed event is removed as a newer
    /// event of its key is appended.
    Newest,
    /// The events of the period before the leader's time.
    Period(Duration),
}

/// What a store host is told when the declaration changes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Configuration {
    /// The store hosts, in the declaration's order.
    pub members: Vec<String>,
    /// What each topic keeps; a topic not named keeps every event.
    pub topics: BTreeMap<Topic, Keep>,
    /// Whether this is the locket's first declaration, whose first member initialises a new log.
    /// A store with an empty directory otherwise waits for the leader to add it.
    pub initialise: bool,
}
