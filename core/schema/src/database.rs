//! The values the database takes and returns: a [`Record`] at a [`Position`], with an optional
//! [`File`] named by its [`Hash`](struct@Hash); a [`Put`], conditional on the value its key is
//! [`Expected`] to have, and the [`Conflict`] of a put whose condition does not hold; and a
//! [`Page`] of a topic's events from a [`Start`], which a [`Table`] folds.
//!
//! [`Database`] is the database's operations, `append`, `next` and `file`, as one caller sees them:
//! the crate `kernel` implements it for a kernel's own component, and the crate `locket` through
//! `locket:database` in a component. On top of it, a [`Topic`] is one of locket's topics, read and
//! written as its event type; [`Pages`] reads a topic page after page; and [`Followed`] is a topic
//! kept folded to its [`Table`].
//!
//! An event of one of locket's topics is written with [`Put::set`], [`Put::publish`] and
//! [`Put::delete`], and read back as its type with [`Record::decode`].
//!
//! [`Next`], [`ReadFile`] and [`Append`] are the requests of `locket:database`, as a kernel carries
//! them to `database` in a message. The file of each put that has one is a stream of the message, in
//! the order of the puts, and the response to a request for a file has the file's bytes as its one
//! stream. Each value here is encoded as the WIT value it stands for.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::str::FromStr;

use postcard_schema::Schema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::{Caller, ParseError, Result, TopicName, Transient};

mod topic;

pub use topic::{Followed, Pages, Topic};

include!(concat!(env!("OUT_DIR"), "/database/read.rs"));
include!(concat!(env!("OUT_DIR"), "/database/write.rs"));

/// The request of the function `file`, whose name is that of the value [`File`].
pub use read_requests::File as ReadFile;

/// The maximum size of an event's value, in bytes: 1 MiB.
pub const VALUE: usize = 1 << 20;

/// The maximum size of an event's key, in bytes.
pub const KEY: usize = 1 << 10;

/// The maximum number of puts in a batch.
pub const BATCH: usize = 256;

/// The database's operations, as one caller sees them: the caller writes every event it appends,
/// and reads and writes its own topics alone
/// ([`Declaration::owns`](crate::declaration::Declaration::owns)). Clones share the database.
pub trait Database: Clone + Send + Sync + 'static {
    /// A file's bytes as this side of the database carries them, written into a put or read.
    type Contents;

    /// Appends all of `puts` to `topic` or none of them, at consecutive positions, and returns the
    /// position of the first; otherwise returns the conflict of the first put whose condition does
    /// not hold. `cause` is the event they answer or result from. It is sent once: an append that
    /// fails with [`Error::Retry`](crate::Error::Retry) may still have been written.
    fn append(
        &self,
        topic: &TopicName,
        puts: Vec<Put<Self::Contents>>,
        cause: Option<Position>,
    ) -> impl Future<Output = Result<Result<Position, Conflict>>> + Send;

    /// Returns the next page of `topic`, or of its key `key` alone, from `start`. It waits for the
    /// database while that does not answer, and fails only if the database refuses it for good. A
    /// caller that needs a deadline sets one.
    fn next(
        &self,
        topic: &TopicName,
        key: Option<&str>,
        start: Start,
    ) -> impl Future<Output = Result<Page>> + Send;

    /// Returns the bytes of the file of the event of `topic` at `position`, verified against its
    /// hash as they are read.
    fn file(
        &self,
        topic: &TopicName,
        position: Position,
    ) -> impl Future<Output = Result<Self::Contents>> + Send;

    /// Reports `error` for the event of `topic` at `position`, whose value is not of the topic's
    /// type, and which a [`Table`] folded as no value.
    fn undecodable(topic: &TopicName, position: Position, error: &postcard::Error);
}

/// The reason a [`Topic`] failed on its own side of the [`Database`].
#[derive(Debug, thiserror::Error)]
pub enum Error {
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

/// An event's place in the database: one sequence across all topics, which goes on from the time in
/// milliseconds each time the database is opened. The positions of one topic therefore have gaps.
/// [`Position::ZERO`] is before every event.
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
pub struct Position(u64);

impl Position {
    /// The position before the first event: that of an empty database.
    pub const ZERO: Position = Position(0);

    /// Returns the position after this one.
    ///
    /// # Panics
    ///
    /// Panics if the database exceeds 2^64 events.
    #[must_use]
    pub fn next(self) -> Position {
        Position(
            self.0
                .checked_add(1)
                .expect("the database holds fewer than 2^64 events"),
        )
    }
}

impl From<u64> for Position {
    fn from(position: u64) -> Self {
        Position(position)
    }
}

impl From<Position> for u64 {
    fn from(position: Position) -> Self {
        position.0
    }
}

impl fmt::Display for Position {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

/// The BLAKE3 hash of a file, which names it.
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

/// What an event says of its file: the hash that names it, and its size.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema,
)]
pub struct File {
    /// The BLAKE3 hash of the bytes.
    #[serde(with = "listed")]
    pub hash: Hash,
    /// The number of bytes.
    pub size: u64,
}

/// One event of a topic, with a value of type `V`: the appended bytes, or a decoded event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Record<V = Vec<u8>> {
    /// The place of the event in the database.
    pub position: Position,
    /// The key of the event, or `None` for an event published without one.
    pub key: Option<String>,
    /// The value, or `None` for the key's removal.
    pub value: Option<V>,
    /// The event's file, if it has one.
    pub file: Option<File>,
    /// Who wrote the event, as named by the kernel.
    pub by: Caller,
    /// The database's time in milliseconds since the Unix epoch, never less than that of the
    /// event before.
    #[serde(with = "instant")]
    pub time: u64,
    /// The event that this one answers or results from, if its writer named one.
    pub cause: Option<Position>,
}

/// A [`struct@Hash`] as the WIT's `list<u8>`.
mod listed {
    use serde::{Deserialize, Deserializer, Serialize as _, Serializer, de};

    use super::Hash;

    pub(super) fn serialize<S: Serializer>(hash: &Hash, serializer: S) -> Result<S::Ok, S::Error> {
        hash.0[..].serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(source: D) -> Result<Hash, D::Error> {
        let bytes = Vec::<u8>::deserialize(source)?;
        Hash::try_from(&bytes[..]).map_err(de::Error::custom)
    }
}

/// Milliseconds since the Unix epoch as `wasi:clocks`'s `instant`: its seconds, then its
/// nanoseconds.
mod instant {
    use serde::{Deserialize, Deserializer, Serialize as _, Serializer, de};

    pub(super) fn serialize<S: Serializer>(time: &u64, serializer: S) -> Result<S::Ok, S::Error> {
        super::instant_of(*time).serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(source: D) -> Result<u64, D::Error> {
        let (seconds, nanoseconds) = Deserialize::deserialize(source)?;
        super::millis(seconds, nanoseconds).map_err(de::Error::custom)
    }
}

/// Returns `time`, in milliseconds since the Unix epoch, as `wasi:clocks`'s `instant`: its seconds,
/// and its nanoseconds past them.
fn instant_of(time: u64) -> (i64, u32) {
    let seconds = i64::try_from(time / 1000).expect("a thousandth of a u64 fits an i64");
    let nanoseconds = u32::try_from(time % 1000).expect("below 1000") * 1_000_000;
    (seconds, nanoseconds)
}

/// Returns the milliseconds since the Unix epoch of `wasi:clocks`'s `instant` of `seconds` and
/// `nanoseconds`.
///
/// # Errors
///
/// Returns [`ParseError`] for a time before the epoch, or past what a `u64` of milliseconds holds.
pub fn millis(seconds: i64, nanoseconds: u32) -> Result<u64, ParseError> {
    let refused = || ParseError::new("event time", format!("{seconds} s {nanoseconds} ns"));
    let whole = u64::try_from(seconds).map_err(|_| refused())?;
    (whole.checked_mul(1000))
        .and_then(|time| time.checked_add(u64::from(nanoseconds / 1_000_000)))
        .ok_or_else(refused)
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
            position: self.position,
            key: self.key,
            value,
            file: self.file,
            by: self.by,
            time: self.time,
            cause: self.cause,
        }
    }
}

/// One event to append to a topic, with a file of type `B`: the bytes a caller writes, or the
/// [`File`] that names them once they are stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Put<B = File> {
    /// The key of the event, or `None` for an event without one.
    pub key: Option<String>,
    /// The value, or `None` to remove the key.
    pub value: Option<Vec<u8>>,
    /// The file, which only an event with a value has.
    pub file: Option<B>,
    /// The value the key must have for the batch to be appended, or `None` for no condition.
    pub expected: Option<Expected>,
}

/// The value a put requires its key to have, as the batch finds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Schema)]
pub enum Expected {
    /// The key has no value: it has no event, or its newest event is a removal.
    Absent,
    /// The key's newest event has a value, and is at this position.
    Newest(Position),
}

impl Expected {
    /// Returns what a key whose newest event with a value is at `newest`, or that has none,
    /// is expected to be.
    pub fn of(newest: Option<Position>) -> Expected {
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
            file: None,
            expected: None,
        }
    }

    /// Returns the put of `event` on the topic of `E`, whose events have no key.
    pub fn publish<E: crate::Event<Key = ()>>(event: &E) -> Put<B> {
        Put {
            key: None,
            value: Some(crate::encode(event)),
            file: None,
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
            file: None,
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

    /// Returns the put with `file` as its event's file.
    #[must_use]
    pub fn file(self, file: B) -> Put<B> {
        Put {
            file: Some(file),
            ..self
        }
    }

    /// Returns the put with its file, if it has one, replaced by `f` of it.
    pub fn map_file<C>(self, f: impl FnOnce(B) -> C) -> Put<C> {
        Put {
            key: self.key,
            value: self.value,
            file: self.file.map(f),
            expected: self.expected,
        }
    }
}

/// The reason a batch was not appended: the condition of one put did not hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Conflict {
    /// The position of the put in the batch.
    pub index: u32,
    /// The position of the newest event of the put's key, if that event has a value.
    pub newest: Option<Position>,
}

/// Where a page begins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Schema)]
pub enum Start {
    /// The first event the topic holds.
    All,
    /// The first event that is the newest of its key and has a value.
    Newest,
    /// The first event after the position: the [`Page::next`] of the page before.
    After(Position),
}

/// Some of a topic's events, in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Page {
    /// The events: at most 256 of them, or 1 MiB of their values.
    pub events: Vec<Record>,
    /// Where the next page begins ([`Start::After`]).
    pub next: Position,
    /// Whether the topic had no later event when the page was read.
    pub last: bool,
}

/// A topic folded to the newest event of each key, and the newest event without a key, with
/// values of type `V`: the result of folding its pages in order.
///
/// A removal unbinds its key. A value that is not a valid `V` binds its key to no value and keeps
/// its position, so the fold depends only on the topic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table<V> {
    keyed: BTreeMap<String, Record<V>>,
    unkeyed: Option<Record<V>>,
    position: Position,
    complete: bool,
}

impl<V> Default for Table<V> {
    fn default() -> Self {
        Table {
            keyed: BTreeMap::new(),
            unkeyed: None,
            position: Position::ZERO,
            complete: false,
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

    /// Returns the value of `key` as a put expects it ([`Put::expected`]): the position of its
    /// newest event, whose value may not be a valid `V`, or absent where a removal unbound it or
    /// it has no event.
    pub fn expected(&self, key: &str) -> Expected {
        Expected::of(self.keyed.get(key).map(|event| event.position))
    }

    /// Returns the position the table is folded to: it holds the state of its topic there once it
    /// [is complete](Table::is_complete).
    pub fn position(&self) -> Position {
        self.position
    }

    /// Returns whether the table has held the whole state of its topic: whether a page that was
    /// the last has been folded.
    pub fn is_complete(&self) -> bool {
        self.complete
    }
}

impl<V: DeserializeOwned> Table<V> {
    /// Folds `page`, the page after the last one folded. An event whose value is not the postcard
    /// encoding of a `V` binds its key to no value, and is passed to `undecodable` with its position
    /// and postcard's error.
    pub fn fold(&mut self, page: Page, mut undecodable: impl FnMut(Position, &postcard::Error)) {
        for event in page.events {
            let Some(value) = &event.value else {
                match &event.key {
                    Some(key) => drop(self.keyed.remove(key)),
                    None => self.unkeyed = None,
                }
                continue;
            };
            let value = match crate::decode::<V>(value) {
                Ok(value) => Some(value),
                Err(error) => {
                    undecodable(event.position, &error);
                    None
                }
            };
            let key = event.key.clone();
            let folded = event.with_value(value);
            match key {
                Some(key) => drop(self.keyed.insert(key, folded)),
                None => self.unkeyed = Some(folded),
            }
        }
        self.position = page.next;
        self.complete |= page.last;
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use expect_test::expect;

    use super::*;
    use crate::kernel::Status;
    use crate::native::KERNEL;
    use crate::test::{CLOUD, GUEST, declaration, status};
    use crate::{Name, Placement};

    /// Returns the status event of `host` at `position`, with `value`, or a removal if `value` is
    /// `None`.
    fn event<V>(position: u64, host: &Name, value: Option<V>) -> Record<V> {
        Record {
            position: Position::from(position),
            key: Some(host.to_string()),
            value,
            file: None,
            by: Caller::Component(Placement {
                component: KERNEL,
                host: host.clone(),
            }),
            time: 0,
            cause: None,
        }
    }

    /// Returns the last page, of `events`, whose next begins after `next`.
    fn page(events: impl Into<Vec<Record>>, next: u64) -> Page {
        Page {
            events: events.into(),
            next: Position::from(next),
            last: true,
        }
    }

    #[test]
    fn a_table_is_the_fold_of_each_keys_newest_event() {
        let declaration = declaration();
        let (cloud, guest) = (status(&declaration, &CLOUD), status(&declaration, &GUEST));
        let older = Status {
            serial: None,
            ..cloud.clone()
        };
        let first = Page {
            last: false,
            ..page(
                [
                    event(1, &CLOUD, Some(crate::encode(&older))),
                    event(2, &GUEST, Some(crate::encode(&guest))),
                ],
                2,
            )
        };
        let second = page(
            [
                event(5, &CLOUD, Some(crate::encode(&cloud))),
                event(6, &GUEST, None),
            ],
            9,
        );
        let mut table = Table::<Status>::default();
        let mut complete = Vec::new();
        for page in [first, second] {
            table.fold(page, |_, error| panic!("a status: {error}"));
            complete.push(table.is_complete());
        }
        assert_eq!(complete, [false, true]);
        assert_eq!(
            table.iter().collect::<Vec<_>>(),
            [(Some(CLOUD.as_str()), &event(5, &CLOUD, Some(cloud)))]
        );
        let expected = |host: &Name| table.expected(host.as_str());
        assert_eq!(expected(&CLOUD), Expected::Newest(Position::from(5)));
        assert_eq!(expected(&GUEST), Expected::Absent);
        assert_eq!(table.position(), Position::from(9));
    }

    #[test]
    fn a_value_of_another_type_binds_its_key_to_none_and_keeps_its_position() {
        let mut table = Table::<Status>::default();
        let status = crate::encode(&status(&declaration(), &CLOUD));
        let events = [
            event(1, &CLOUD, Some(status)),
            event(3, &CLOUD, Some(vec![0xff])),
        ];
        let mut defects = Vec::new();
        table.fold(page(events, 3), |position, _| defects.push(position));
        assert_eq!(defects, [Position::from(3)]);
        assert_eq!(table.get(CLOUD.as_str()), None);
        let expected = table.expected(CLOUD.as_str());
        assert_eq!(expected, Expected::Newest(Position::from(3)));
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

    #[test]
    fn a_time_before_the_epoch_or_past_a_u64_of_milliseconds_is_refused() {
        assert_matches!(millis(2, 250_999_999), Ok(2250));
        assert_eq!(instant_of(2250), (2, 250_000_000));
        assert_matches!(millis(-1, 0), Err(ParseError { .. }));
        assert_matches!(millis(i64::MAX, 0), Err(ParseError { .. }));
    }

    // Kernels of two versions send each other these requests during a deploy, so their schemas are
    // pinned. The crate `kernel` pins the bytes of a page against the WIT's.
    #[test]
    fn schemas() {
        expect![[r#"
            Append f087f0ce7cb15fd3
            Next f2550ca15b9bcd6b
            ReadFile 5714f45edc037473
            Expected 7fbefeeb335a33d2
            Conflict c41715d7ecd23734
            Start 6c10467ae7591d8e
        "#]]
        .assert_eq(&schemas!(Append, Next, ReadFile, Expected, Conflict, Start));
    }
}
