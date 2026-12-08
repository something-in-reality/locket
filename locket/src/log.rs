//! `locket:log@1`: the ordered record of events.
//!
//! One totally ordered store of events, each on a topic at an offset, stamped with its author and
//! the time. A topic is read as its history, in the order of the offsets, or as the newest event
//! of each key.
//!
//! The three imports of a topic carry this one [`Request`]. `log` authorizes each by the
//! principal and the declaration's routes, as a broker's access control list does: a component
//! appends to a topic its world produces, reads one it reads, and polls one it consumes.
//!
//! # Consumer groups
//!
//! The replicas of a component that consumes a topic are one consumer group, named for the
//! component. The group shares the topic by key: every event of one key goes to one replica, in
//! the order of the offsets. `log` holds each group's position. A replica [`Poll`](Request::Poll)s
//! the next events and [`Commit`](Request::Commit)s each with the result of handling it: handled,
//! [`Error::Retry`], after which the event is taken again with backoff, or [`Error::Reject`],
//! which records it on [`DeadLetter`]'s topic and moves on. Delivery is at least once.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::{Blob, Error, Event, Principal, Result, decode};

/// A request of `log`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Request {
    /// Appends an event to `topic`. Sent on the topic's `producer`. Gets
    /// [`Response::Appended`], or [`Response::Conflict`] where `expected` does not hold.
    Append {
        /// The topic, as [`Event::TOPIC`] names it.
        topic: String,
        /// The encoding of the event's key.
        key: Vec<u8>,
        /// The encoding of the event; `None` removes the key.
        value: Option<Vec<u8>>,
        /// The blobs the event names, which `log` pins while the event is its key's newest.
        blobs: Vec<Blob>,
        /// What the key's newest event must be for the append to happen.
        expected: Expected,
    },
    /// Returns the newest event of `key`. Sent on the topic's `reader`. Gets
    /// [`Response::Record`].
    Get {
        /// The topic.
        topic: String,
        /// The encoding of the key.
        key: Vec<u8>,
    },
    /// Returns the newest event of each key that holds one, in the order of the keys' encodings.
    /// Sent on the topic's `reader`. Gets [`Response::Records`].
    List {
        /// The topic.
        topic: String,
        /// The key the first event returned is after.
        after: Option<Vec<u8>>,
        /// The most events to return.
        limit: u32,
    },
    /// Returns the topic's events in the order of their offsets. Sent on the topic's `reader`.
    /// Gets [`Response::Records`].
    Range {
        /// The topic.
        topic: String,
        /// The offset the first event returned is after.
        after: Option<u64>,
        /// The most events to return.
        limit: u32,
        /// Whether to wait for an event where the topic holds none after `after`.
        wait: bool,
    },
    /// Takes the next events of `topic` for the sender's consumer group, waiting for one. Sent
    /// on the topic's `consumer`. Gets [`Response::Records`].
    Poll {
        /// The topic.
        topic: String,
        /// The most events to return.
        limit: u32,
    },
    /// Commits the event at `offset` for the sender's consumer group. Sent on the topic's
    /// `consumer`. Gets [`Response::Committed`].
    Commit {
        /// The topic.
        topic: String,
        /// The offset of an event a [`Poll`](Request::Poll) returned.
        offset: u64,
        /// The result of handling the event.
        result: Result<()>,
    },
}

impl crate::Request for Request {
    const PACKAGE: &'static str = "locket:log@1";
    type Response = Response;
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

/// A response of `log`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Response {
    /// The event was appended at this offset.
    Appended(u64),
    /// The event was not appended.
    Conflict(Conflict),
    /// The key's newest event: its removal, with no value, where the key was removed; `None`
    /// where the key was never written.
    Record(Option<Record>),
    /// Events, in the order asked for.
    Records(Vec<Record>),
    /// The commit is stored.
    Committed,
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
    /// Returns [`Error::Reject`] where its key or value is not the encoding of `E`'s.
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

/// An event a consumer group rejected. `log` publishes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct DeadLetter {
    /// The consumer group: the component's name.
    pub group: String,
    /// The topic of the rejected event.
    pub topic: String,
    /// The offset of the rejected event.
    pub offset: u64,
    /// Why the group's handler rejected it.
    pub reason: String,
}

impl Event for DeadLetter {
    const TOPIC: &'static str = "locket:dead-letter@1";
    type Key = (String, String, u64);

    fn key(&self) -> Self::Key {
        (self.group.clone(), self.topic.clone(), self.offset)
    }
}

/// Returns the outcome of an append from its response.
pub(crate) fn appended(response: Response) -> Result<Result<u64, Conflict>> {
    match response {
        Response::Appended(offset) => Ok(Ok(offset)),
        Response::Conflict(conflict) => Ok(Err(conflict)),
        other => Err(unexpected(&other)),
    }
}

/// Returns the events of a response, decoded as `E`'s.
pub(crate) fn records<E: Event>(response: Response) -> Result<Vec<crate::Record<E>>> {
    match response {
        Response::Records(records) => records.into_iter().map(Record::decode).collect(),
        other => Err(unexpected(&other)),
    }
}

/// Returns the error for a response that does not answer the request sent.
pub(crate) fn unexpected(response: &Response) -> Error {
    Error::Reject(format!("unexpected response of `log`: {response:?}"))
}
