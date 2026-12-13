//! The types the log stores and receives: [`Record`], [`Put`], [`When`] and [`Offset`], which are
//! defined in `schema`, and [`Configuration`].

use std::collections::BTreeMap;

pub use schema::log::{Offset, Put, Record, When};
use schema::{Retention, TopicName};

/// Returns `offset` as a store key, its big-endian bytes, which sort in offset order.
pub(crate) fn to_key(offset: Offset) -> [u8; 8] {
    u64::from(offset).to_be_bytes()
}

/// Returns the offset encoded in a store key, or `None` if the key is not 8 bytes.
pub(crate) fn from_key(key: &[u8]) -> Option<Offset> {
    key.try_into()
        .ok()
        .map(u64::from_be_bytes)
        .map(Offset::from)
}

/// The configuration a `log` host receives when the declaration changes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Configuration {
    /// The `log` hosts, in the declaration's order.
    pub(crate) members: Vec<String>,
    /// The retention of each topic; a topic not listed keeps every event.
    pub(crate) topics: BTreeMap<TopicName, Retention>,
}
