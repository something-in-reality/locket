//! The values the database stores, accepts and yields: a [`Record`] at an [`Offset`], with an
//! optional [`Body`] named by its [`Hash`](struct@Hash); a [`Put`], conditional on the value its
//! key is [`Expected`] to have, and the [`Conflict`] of a put whose condition does not hold; and an
//! [`Item`] of a subscription from a [`Start`], which a [`Table`] folds.
//!
//! [`Database`] is the database's operations, `append`, `subscribe` and `read`, as seen by one
//! principal: the crate `database` implements it in a kernel, and the crate `locket` through
//! `locket:database` in a component. On top of it, a [`Topic`] is one of locket's topics, read and
//! written as its event type; a [`Subscription`] is the state of the topic followed by its
//! changes, which a [`Table`] folds; and [`Followed`] is a subscription with the table it folds.
//!
//! An event of one of locket's topics is written with [`Put::set`], [`Put::publish`] and
//! [`Put::delete`], and read back as its type with [`Record::decode`].
//!
//! [`Subscribe`] and [`Read`] are the requests of `locket:database/read`, and [`Append`] that of
//! `locket:database/write`, as a kernel sends them to `database` in a message. The body of each put
//! that has one is a stream of the message, in the order of the puts. The response to [`Subscribe`]
//! has one stream, whose frames are the subscription's items, each [`Item`] as postcard, ending
//! with the subscription's error if it ends with one; the response to [`Read`] has one stream, the
//! body's bytes.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::str::FromStr;

use futures::Stream;
use postcard_schema::Schema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::{ParseError, Principal, Result, TopicName, Transient};

mod topic;

pub use topic::{Followed, Subscription, Topic};

include!(concat!(env!("OUT_DIR"), "/database/read.rs"));
include!(concat!(env!("OUT_DIR"), "/database/write.rs"));

/// The maximum size of an event's value, in bytes: 1 MiB.
pub const VALUE: usize = 1 << 20;

/// The maximum size of an event's key, in bytes.
pub const KEY: usize = 1 << 10;

/// The maximum number of puts in a batch.
pub const BATCH: usize = 256;

/// The database's operations, as seen by one principal: every append is authored by that
/// principal, and every operation is admitted by the principal's connections.
///
/// An append returns once and classifies its failure. A subscription waits for the database and
/// resumes on its own while one primary serves it; reading a key's newest event folds the topic
/// up to the first bookmark. A read fails only if the database refuses it for good. A caller that
/// needs a deadline sets one.
pub trait Database {
    /// The reason the database did not perform the requested operation.
    type Error: From<Error>;

    /// The items of an admitted subscription: the events the topic holds, a bookmark, then each
    /// batch followed by its bookmark. If the instance serving it is lost, the subscription
    /// resumes after the last yielded item, without repeating any item. It ends after the first
    /// failure that is not transient, which it yields, and with a transient failure once a
    /// declaration names another primary than the one that served it: that primary's events may
    /// differ from those yielded, so a new subscription folds them from the start.
    type Items: Stream<Item = Result<Item, Self::Error>> + Unpin;

    /// A body's bytes as this side of the database carries them, written into a put or read.
    type Contents;

    /// Appends all of `puts` to `topic` or none of them, at consecutive offsets, and returns the
    /// offset of the first; otherwise returns the conflict of the first put whose condition does
    /// not hold.
    fn append(
        &self,
        topic: &TopicName,
        puts: Vec<Put<Self::Contents>>,
    ) -> impl Future<Output = Result<Result<Offset, Conflict>, Self::Error>>;

    /// Subscribes to `topic`, or only to its key `key`, from `start`, and returns the items once
    /// the database admits the subscription, waiting while no instance answers.
    fn subscribe(
        &self,
        topic: &TopicName,
        key: Option<&str>,
        start: Start,
    ) -> impl Future<Output = Result<Self::Items, Self::Error>>;

    /// Returns the body whose hash is `hash`, which an event of `topic` names, verified against
    /// the hash as it is read.
    fn read(
        &self,
        topic: &TopicName,
        hash: &Hash,
    ) -> impl Future<Output = Result<Self::Contents, Self::Error>>;

    /// Reports `error` for an event of `topic` at or before `bookmark` whose value is not of the
    /// topic's type, and which a [`Table`] folded as no value.
    fn undecodable(topic: &TopicName, bookmark: Offset, error: &postcard::Error);

    /// Returns whether `error` is transient: an operation that failed with it may succeed if
    /// repeated, and a subscription that ended with it is created again ([`Followed`]).
    fn is_transient(error: &Self::Error) -> bool;
}

/// The reason a [`Topic`] or a [`Subscription`] failed on its own side of the [`Database`].
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The subscription has ended, after yielding the failure that ended it.
    #[error("subscription ended")]
    Ended,
    /// An append without a condition received a conflict.
    #[error("unconditional append conflicted")]
    Conflict(Conflict),
    /// An event's value is not the postcard encoding of its topic's type.
    #[error("event does not match its topic's type")]
    Decode(#[source] postcard::Error),
}

impl Transient for Error {
    /// No error from the typed topic is transient.
    fn is_transient(&self) -> bool {
        false
    }
}

/// A position in the database: one sequence across all topics, from 1. The offsets of one topic
/// therefore have gaps. [`Offset::ZERO`] is before every event.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    Schema,
)]
pub struct Offset(u64);

impl Offset {
    /// The offset before the first event: the newest offset of a key with no value, and the
    /// bookmark of an empty database.
    pub const ZERO: Offset = Offset(0);

    /// Returns the offset after this one.
    ///
    /// # Panics
    ///
    /// Panics if the database exceeds 2^64 events.
    #[must_use]
    pub fn next(self) -> Offset {
        Offset(
            self.0
                .checked_add(1)
                .expect("the database holds fewer than 2^64 events"),
        )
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

/// The BLAKE3 hash of a body, which names it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct Hash(pub [u8; 32]);

impl Hash {
    /// Returns the hash of `bytes`.
    pub fn of(bytes: &[u8]) -> Hash {
        Hash(*blake3::hash(bytes).as_bytes())
    }
}

impl From<blake3::Hash> for Hash {
    fn from(hash: blake3::Hash) -> Hash {
        Hash(*hash.as_bytes())
    }
}

impl TryFrom<&[u8]> for Hash {
    type Error = ParseError;

    /// Returns the hash whose 32 bytes are `bytes`.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] if `bytes` is not 32 bytes long.
    fn try_from(bytes: &[u8]) -> Result<Hash, ParseError> {
        let refused = |_| ParseError::new("hash: 32 bytes", format!("{} bytes", bytes.len()));
        <[u8; 32]>::try_from(bytes).map(Hash).map_err(refused)
    }
}

impl fmt::Display for Hash {
    /// Writes the hash as 64 hexadecimal digits.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&blake3::Hash::from_bytes(self.0).to_hex())
    }
}

impl fmt::Debug for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Hash({self})")
    }
}

impl FromStr for Hash {
    type Err = ParseError;

    /// Parses 64 hexadecimal digits.
    fn from_str(s: &str) -> Result<Hash, ParseError> {
        let hash = blake3::Hash::from_hex(s);
        let hash = hash.map_err(|error| ParseError::new("hash", s).with_source(error))?;
        Ok(Hash::from(hash))
    }
}

/// What an event says of its body: the hash that names it, and its size.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema,
)]
pub struct Body {
    /// The BLAKE3 hash of the bytes.
    pub hash: Hash,
    /// The number of bytes.
    pub size: u64,
}

/// One event of the database, with a value of type `V`: the appended bytes, or a decoded event
/// of a topic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Record<V = Vec<u8>> {
    /// The topic of the event.
    pub topic: TopicName,
    /// The position of the event in the database.
    pub offset: Offset,
    /// The key of the event, or `None` for an event published without one.
    pub key: Option<String>,
    /// The value, or `None` for the key's removal.
    pub value: Option<V>,
    /// The event's body, if it has one.
    pub body: Option<Body>,
    /// The principal that appended the event, as named by the kernel.
    pub author: Principal,
    /// The database's time in milliseconds since the Unix epoch, never less than that of the
    /// event before.
    pub time: u64,
}

impl Record {
    /// Returns the event with its value decoded as a `V`.
    ///
    /// # Errors
    ///
    /// Returns postcard's error if the value is not the postcard encoding of a `V`.
    pub fn decode<V: DeserializeOwned>(self) -> Result<Record<V>, postcard::Error> {
        let value = self.value.as_deref().map(crate::decode).transpose()?;
        Ok(self.with_value(value))
    }
}

impl<V> Record<V> {
    /// Returns the event with `value` in place of its value.
    fn with_value<W>(self, value: Option<W>) -> Record<W> {
        Record {
            topic: self.topic,
            offset: self.offset,
            key: self.key,
            value,
            body: self.body,
            author: self.author,
            time: self.time,
        }
    }
}

/// One event to append to a topic, with a body of type `B`: the bytes a caller writes, or the
/// [`Body`] that names them once they are stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Put<B = Body> {
    /// The key of the event, or `None` for an event without one.
    pub key: Option<String>,
    /// The value, or `None` to remove the key.
    pub value: Option<Vec<u8>>,
    /// The body, which only an event with a value has.
    pub body: Option<B>,
    /// The value the key must have for the batch to be appended, or `None` for no condition.
    pub expected: Option<Expected>,
}

/// The value a put requires its key to have, as the batch finds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Schema)]
pub enum Expected {
    /// The key has no value: it has no event, or its newest event is a removal.
    Absent,
    /// The key's newest event has a value, and is at this offset.
    Newest(Offset),
}

impl Expected {
    /// Returns what a key whose newest event with a value is at `newest`, or that has none,
    /// is expected to be.
    pub fn of(newest: Option<Offset>) -> Expected {
        newest.map_or(Expected::Absent, Expected::Newest)
    }
}

impl<B> Put<B> {
    /// Returns the put of `event` as the newest event of its key, on the topic of `E`.
    pub fn set<E: crate::Event>(event: &E) -> Put<B>
    where
        E::Key: fmt::Display,
    {
        Put {
            key: Some(event.key().to_string()),
            value: Some(crate::encode(event)),
            body: None,
            expected: None,
        }
    }

    /// Returns the put of `event` on the topic of `E`, whose events have no key.
    pub fn publish<E: crate::Event<Key = ()>>(event: &E) -> Put<B> {
        Put {
            key: None,
            value: Some(crate::encode(event)),
            body: None,
            expected: None,
        }
    }

    /// Returns a put that removes `key` on the topic of `E`.
    pub fn delete<E: crate::Event>(key: &E::Key) -> Put<B>
    where
        E::Key: fmt::Display,
    {
        Put {
            key: Some(key.to_string()),
            value: None,
            body: None,
            expected: None,
        }
    }

    /// Returns the put, appended only if its key has the value `expected` ([`Table::expected`]).
    #[must_use]
    pub fn expected(self, expected: Expected) -> Put<B> {
        Put {
            expected: Some(expected),
            ..self
        }
    }

    /// Returns the put with `body` as its event's body.
    #[must_use]
    pub fn body(self, body: B) -> Put<B> {
        Put {
            body: Some(body),
            ..self
        }
    }

    /// Returns the put with its body, if it has one, replaced by `f` of it.
    pub fn map_body<C>(self, f: impl FnOnce(B) -> C) -> Put<C> {
        Put {
            key: self.key,
            value: self.value,
            body: self.body.map(f),
            expected: self.expected,
        }
    }
}

/// The reason a batch was not appended: the condition of one put did not hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Conflict {
    /// The position of the put in the batch.
    pub index: u32,
    /// The offset of the newest event of the put's key, if that event has a value.
    pub newest: Option<Offset>,
}

/// The events that a subscription starts with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Schema)]
pub enum Start {
    /// Every event in the topic, then every appended event, in order.
    All,
    /// The newest event of each key that has a value, in order, then every appended event, in
    /// order.
    Newest,
    /// Every event in the topic after the offset, then every appended event, in order.
    After(Offset),
}

/// An item that a subscription yields, with event values of type `V`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Item<V = Vec<u8>> {
    /// An event of the topic.
    Event(Record<V>),
    /// Every event of the subscription at or before this offset has been yielded. One bookmark
    /// follows the events the topic contained when the subscription was admitted, and one follows
    /// each batch read after that; each is above the one before.
    Bookmark(Offset),
}

/// A topic folded to the newest event of each key, and the newest event without a key, with
/// values of type `V`: the result of applying a subscription's items in order.
///
/// A removal unbinds its key. A value that is not a valid `V` binds its key to no value and keeps
/// its offset, so the fold depends only on the topic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table<V> {
    keyed: BTreeMap<String, Record<V>>,
    unkeyed: Option<Record<V>>,
    bookmark: Offset,
    caught_up: bool,
}

impl<V> Default for Table<V> {
    fn default() -> Self {
        Table {
            keyed: BTreeMap::new(),
            unkeyed: None,
            bookmark: Offset::ZERO,
            caught_up: false,
        }
    }
}

impl<V> Table<V> {
    /// Returns the newest event of `key`, if it binds a value.
    pub fn get(&self, key: &str) -> Option<&Record<V>> {
        self.keyed.get(key).filter(|event| event.value.is_some())
    }

    /// Returns each key that binds a value with its newest event, in key order, after the newest
    /// event without a key, as `None`, if it binds a value.
    pub fn iter(&self) -> impl Iterator<Item = (Option<&str>, &Record<V>)> {
        let unkeyed = self.unkeyed.iter().map(|event| (None, event));
        let keyed = (self.keyed.iter()).map(|(key, event)| (Some(key.as_str()), event));
        unkeyed
            .chain(keyed)
            .filter(|(_, event)| event.value.is_some())
    }

    /// Returns the value of `key` as a put expects it ([`Put::expected`]): the offset of its
    /// newest event, whose value may not be a valid `V`, or absent where a removal unbound it or
    /// it has no event.
    pub fn expected(&self, key: &str) -> Expected {
        Expected::of(self.keyed.get(key).map(|event| event.offset))
    }

    /// Returns the offset that every folded item is at or before: the last event's offset, or the
    /// last bookmark.
    pub fn bookmark(&self) -> Offset {
        self.bookmark
    }

    /// Returns whether a bookmark has been folded, meaning the table has contained the complete
    /// state of its topic at some point.
    pub fn caught_up(&self) -> bool {
        self.caught_up
    }
}

impl<V: DeserializeOwned> Table<V> {
    /// Folds `item` into the table, and returns whether it is a bookmark, in which case the
    /// table contains the state of its topic at the bookmark.
    ///
    /// # Errors
    ///
    /// Returns postcard's error if the item is an event whose value is not the postcard encoding
    /// of a `V`. The event is still folded, and its key is bound to no value.
    pub fn apply(&mut self, item: Item) -> Result<bool, postcard::Error> {
        let event = match item {
            Item::Bookmark(offset) => {
                self.bookmark = self.bookmark.max(offset);
                self.caught_up = true;
                return Ok(true);
            }
            Item::Event(event) => event,
        };
        self.bookmark = self.bookmark.max(event.offset);
        let Some(value) = &event.value else {
            match &event.key {
                Some(key) => drop(self.keyed.remove(key)),
                None => self.unkeyed = None,
            }
            return Ok(false);
        };
        let (value, defect) = match crate::decode::<V>(value) {
            Ok(value) => (Some(value), None),
            Err(defect) => (None, Some(defect)),
        };
        let key = event.key.clone();
        let folded = event.with_value(value);
        match key {
            Some(key) => drop(self.keyed.insert(key, folded)),
            None => self.unkeyed = Some(folded),
        }
        defect.map_or(Ok(false), Err)
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use expect_test::expect;

    use super::*;
    use crate::kernel::Status;
    use crate::test::{CLOUD, GUEST, declaration, status};
    use crate::{Event as _, Name};

    /// Returns the status event of `host` at `offset`, with `value`, or a removal if `value` is
    /// `None`.
    fn event(offset: u64, host: &Name, value: Option<Vec<u8>>) -> Item {
        Item::Event(Record {
            topic: Status::TOPIC,
            offset: Offset::from(offset),
            key: Some(host.to_string()),
            value,
            body: None,
            author: Principal::Operator,
            time: 0,
        })
    }

    #[test]
    fn a_table_is_the_fold_of_each_keys_newest_event() {
        let declaration = declaration();
        let (cloud, guest) = (status(&declaration, &CLOUD), status(&declaration, &GUEST));
        let older = Status {
            serial: None,
            ..cloud.clone()
        };
        let items = [
            event(1, &CLOUD, Some(crate::encode(&older))),
            event(2, &GUEST, Some(crate::encode(&guest))),
            event(5, &CLOUD, Some(crate::encode(&cloud))),
            event(6, &GUEST, None),
            Item::Bookmark(Offset::from(9)),
        ];
        let mut table = Table::<Status>::default();
        let bookmarks = items.map(|item| table.apply(item).expect("a status"));
        assert_eq!(bookmarks, [false, false, false, false, true]);
        let newest = Record {
            topic: Status::TOPIC,
            offset: Offset::from(5),
            key: Some(CLOUD.to_string()),
            value: Some(cloud),
            body: None,
            author: Principal::Operator,
            time: 0,
        };
        assert_eq!(
            table.iter().collect::<Vec<_>>(),
            [(Some(CLOUD.as_str()), &newest)]
        );
        let expected = |host: &Name| table.expected(host.as_str());
        assert_eq!(expected(&CLOUD), Expected::Newest(Offset::from(5)));
        assert_eq!(expected(&GUEST), Expected::Absent);
        assert_eq!(
            (table.bookmark(), table.caught_up()),
            (Offset::from(9), true)
        );
    }

    #[test]
    fn a_value_of_another_type_binds_its_key_to_none_and_keeps_its_offset() {
        let mut table = Table::<Status>::default();
        let status = status(&declaration(), &CLOUD);
        table
            .apply(event(1, &CLOUD, Some(crate::encode(&status))))
            .expect("a status");
        let defect = table.apply(event(3, &CLOUD, Some(vec![0xff])));
        assert!(defect.is_err());
        assert_eq!(table.get(CLOUD.as_str()), None);
        let expected = table.expected(CLOUD.as_str());
        assert_eq!(expected, Expected::Newest(Offset::from(3)));
        assert_eq!(table.bookmark(), Offset::from(3));
    }

    #[test]
    fn a_hash_is_written_as_64_hex_digits_and_read_from_32_bytes() {
        let hash = Hash::of(b"content");
        let text = hash.to_string();
        assert_eq!(text.len(), 64);
        assert_matches!(text.parse::<Hash>(), Ok(parsed) if parsed == hash);
        assert_matches!(text[..63].parse::<Hash>(), Err(ParseError { .. }));
        assert_matches!(Hash::try_from(&hash.0[..]), Ok(read) if read == hash);
        assert_matches!(Hash::try_from(&hash.0[..31]), Err(ParseError { .. }));
    }

    // An instance of `database` stores each record in its store, and sends puts and records to the
    // other instances, so these schemas are pinned.
    #[test]
    fn schemas() {
        expect![[r#"
            Record ff2569093e377a25
            Put 8a24c1e1c46935ed
            Offset c10094b6072d260a
            Hash dd4363a16c5b5741
            Body 9475fc3b96060951
            Expected 7fbefeeb335a33d2
            Conflict c41715d7ecd23734
            Start 6c10467ae7591d8e
            Item ec3b534adc2b8c95
            Append 249d6dc1bbf5ca60
            Subscribe f2550ca15b9bcd6b
            Read d4d0cdb719ad1807
        "#]]
        .assert_eq(&schemas!(
            Record, Put, Offset, Hash, Body, Expected, Conflict, Start, Item, Append, Subscribe,
            Read
        ));
    }
}
