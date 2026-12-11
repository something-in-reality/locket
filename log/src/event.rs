//! What the log holds and is told: [`Record`], [`Put`], [`When`] at an [`Offset`], which are
//! `schema`'s, and [`Configuration`].

use std::collections::BTreeMap;

pub use schema::log::{Offset, Put, Record, When};
use schema::{Retention, TopicName};

/// Returns `offset` as a store key: its big-endian bytes, which order as the offsets do.
pub(crate) fn to_key(offset: Offset) -> [u8; 8] {
    u64::from(offset).to_be_bytes()
}

/// Returns the offset a store key holds.
pub(crate) fn from_key(key: &[u8]) -> Option<Offset> {
    key.try_into()
        .ok()
        .map(u64::from_be_bytes)
        .map(Offset::from)
}

/// What a store host is told when the declaration changes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Configuration {
    /// The store hosts, in the declaration's order.
    pub(crate) members: Vec<String>,
    /// What each topic keeps; a topic not named keeps every event.
    pub(crate) topics: BTreeMap<TopicName, Retention>,
    /// Whether this is the locket's first declaration, whose first member initialises a new log.
    /// A store with an empty directory otherwise waits for the leader to add it.
    pub(crate) initialise: bool,
}
