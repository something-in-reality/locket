//! `locket:log@1`: the ordered record of events.
//!
//! One totally ordered store of events, each on a topic at an offset, with a key, stamped with
//! its author and the log's time. A key's newest event is its value, and a removal is an event.
//!
//! A topic's three imports are routed to `log`, which reads the topic and the interface from the
//! [`Import`](crate::Import) a request was sent on. No request names a topic. Each interface has
//! a wire type of its own: [`Producer`], [`Reader`] and [`Consumer`]. The package itself has one
//! operation, [`Named`].
//!
//! # Consumers
//!
//! A component that imports a topic's `consumer` is a consumer of it, named for the component.
//! `log` holds each consumer's position. A replica [`Poll`]s the next events and [`Commit`]s each
//! with the result of handling it: handled; [`Error::Retry`](crate::Error::Retry), after which
//! the event is taken again with backoff; or [`Error::Reject`](crate::Error::Reject), which
//! records it on [`DeadLetter`]'s topic and moves on. Delivery is at least once.
//!
//! One replica of a consumer is active at a time: a poll takes or renews a lease on the
//! consumer's position, and another replica's poll returns nothing while it is held.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::{Blob, Event, Hash, Package, Principal, Request, Result, decode};

/// The package `locket:log@1`, by name and major version.
const PACKAGE: &str = "locket:log@1";

/// The operations sent on a topic's `producer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema, derive_more::From)]
pub enum Producer {
    /// Appends an event.
    Append(Append),
}

impl Package for Producer {
    const NAME: &'static str = PACKAGE;
}

/// The operations sent on a topic's `reader`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema, derive_more::From)]
pub enum Reader {
    /// Returns a key's newest event.
    Get(Get),
    /// Returns the newest event of each key.
    List(List),
    /// Returns the topic's events in order.
    Range(Range),
}

impl Package for Reader {
    const NAME: &'static str = PACKAGE;
}

/// The operations sent on a topic's `consumer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema, derive_more::From)]
pub enum Consumer {
    /// Takes the next events.
    Poll(Poll),
    /// Commits an event taken.
    Commit(Commit),
}

impl Package for Consumer {
    const NAME: &'static str = PACKAGE;
}

/// Appends an event to the topic, where the key's newest event is as `expected`.
///
/// Gets the event's offset, or the [`Conflict`] where `expected` does not hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Append {
    /// The encoding of the event's key.
    pub key: Vec<u8>,
    /// The encoding of the event; `None` removes the key.
    pub value: Option<Vec<u8>>,
    /// The blobs the event names.
    pub blobs: Vec<Blob>,
    /// What the key's newest event must be for the append to happen.
    pub expected: Expected,
}

impl Request for Append {
    type Response = Result<u64, Conflict>;
    type Package = Producer;
}

/// Returns the newest event of `key`: its removal, with no value, where the key was removed;
/// `None` where the key was never written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Get {
    /// The encoding of the key.
    pub key: Vec<u8>,
}

impl Request for Get {
    type Response = Option<Record>;
    type Package = Reader;
}

/// Returns the newest event of each key that holds one, in the order of the keys' encodings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct List {
    /// The encoding of the key the first event returned is after.
    pub after: Option<Vec<u8>>,
    /// The most events to return.
    pub limit: u32,
}

impl Request for List {
    type Response = Vec<Record>;
    type Package = Reader;
}

/// Returns the topic's events in the order of their offsets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Range {
    /// The offset the first event returned is after.
    pub after: Option<u64>,
    /// The most events to return.
    pub limit: u32,
    /// Whether to wait for an event where the topic holds none after `after`.
    pub wait: bool,
}

impl Request for Range {
    type Response = Vec<Record>;
    type Package = Reader;
}

/// Takes the next events of the topic after the sender's consumer's position, and takes or
/// renews its lease on that position. Waits for an event for at most half the lease, and
/// returns none where none came or another replica holds the lease.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Poll {
    /// The most events to return.
    pub limit: u32,
}

impl Request for Poll {
    type Response = Vec<Record>;
    type Package = Consumer;
}

/// Commits the event at `offset` for the sender's consumer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Commit {
    /// The offset of an event a [`Poll`] returned.
    pub offset: u64,
    /// The result of handling the event.
    pub result: Result<()>,
}

impl Request for Commit {
    type Response = ();
    type Package = Consumer;
}

/// Returns which of the hashes the newest event of any key names, in order: what a store host
/// keeps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Named(pub Vec<Hash>);

impl Package for Named {
    const NAME: &'static str = PACKAGE;
}

impl Request for Named {
    type Response = Vec<bool>;
    type Package = Self;
}

/// What a key's newest event must be for an append to happen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Expected {
    /// Anything.
    Any,
    /// The key holds no event, or its newest removes it.
    Absent,
    /// The key's newest event is at this offset.
    At(u64),
}

/// Why a conditional append did not happen: the offset of the key's newest event, or `None`
/// where the key holds none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Conflict(pub Option<u64>);

/// An event as `log` holds it, its key and value still encoded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Record {
    /// Its position in the log's one sequence.
    pub offset: u64,
    /// When `log` stored it, in nanoseconds since the Unix epoch.
    pub time: u64,
    /// Who published it.
    pub author: Principal,
    /// The encoding of its key.
    pub key: Vec<u8>,
    /// The encoding of the event; `None` where it removes its key.
    pub value: Option<Vec<u8>>,
    /// The blobs it names.
    pub blobs: Vec<Blob>,
}

impl Record {
    /// Decodes the record as an event of `E`'s topic.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`](crate::Error::Reject) where its key or value is not the encoding
    /// of `E`'s.
    pub fn decode<E: Event>(self) -> Result<crate::Record<E>> {
        Ok(crate::Record {
            offset: self.offset,
            time: self.time,
            author: self.author,
            key: decode(&self.key)?,
            value: self.value.as_deref().map(decode).transpose()?,
        })
    }
}

/// An event a consumer rejected. `log` publishes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct DeadLetter {
    /// The consumer: the component's name.
    pub consumer: String,
    /// The topic of the rejected event.
    pub topic: String,
    /// The offset of the rejected event.
    pub offset: u64,
    /// Why the consumer rejected it.
    pub reason: String,
}

impl Event for DeadLetter {
    const TOPIC: &'static str = "locket:dead-letter@1";
    type Key = (String, String, u64);

    fn key(&self) -> Self::Key {
        (self.consumer.clone(), self.topic.clone(), self.offset)
    }
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn schemas() {
        expect![[r#"
            Producer d64b454de94618cc
            Reader 8b13b68da4051bd8
            Consumer 7051d134b10d2672
            Append 8a4a9a8981da6f77
            Get ad1a10cdcec58e94
            List fba06076f07eb288
            Range 281e538447bd3a9d
            Poll ea02e5c33e516a38
            Commit b2f9af396e318a7b
            Named 3902bcb2d9622d70
            Expected d062318e338f1825
            Conflict 44079a3d1b2e01d3
            Record b2a87735980535a4
            DeadLetter 4c36653779489c8b
        "#]].assert_eq(&schemas!(
            Producer, Reader, Consumer, Append, Get, List, Range, Poll, Commit, Named, Expected,
            Conflict, Record, DeadLetter,
        ));
    }
}
