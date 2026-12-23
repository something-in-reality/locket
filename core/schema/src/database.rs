//! What the database takes and returns, and its typed topics.
//!
//! A [`Topic`] is one of locket's topics, read and written as its event; [`Followed`] is a topic
//! kept folded to its [`Table`]. The crate `kernel` implements [`Database`] for a kernel's own
//! component, and the crate `locket` for a component. The file of each [`Put`] that has one is a
//! stream of the request, in the order of the puts.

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

pub use read_requests::File as ReadFile;

/// The most bytes of an event's value.
pub const VALUE: usize = 1 << 20;

/// The most bytes of an event's key.
pub const KEY: usize = 1 << 10;

/// The most puts in a batch.
pub const BATCH: usize = 256;

/// The database as one caller sees it, who writes every event that it appends.
pub trait Database: Clone + Send + Sync + 'static {
    /// The bytes of a file, written into a put or read.
    type Contents;

    /// Appends all of `puts` to `topic`, or none of them, and returns the position of the first, or
    /// the conflict of the first put whose condition does not hold.
    fn append(
        &self,
        topic: &TopicName,
        puts: Vec<Put<Self::Contents>>,
        cause: Option<Position>,
    ) -> impl Future<Output = Result<Result<Position, Conflict>>> + Send;

    /// Returns the next page of `topic`, or of its key `key` alone, from `start`.
    fn next(
        &self,
        topic: &TopicName,
        key: Option<&str>,
        start: Start,
    ) -> impl Future<Output = Result<Page>> + Send;

    /// Returns the bytes of the file of the event of `topic` at `position`, from the byte `start`.
    fn file(
        &self,
        topic: &TopicName,
        position: Position,
        start: u64,
    ) -> impl Future<Output = Result<Self::Contents>> + Send;

    /// Reports an event whose value is not of the topic's type, which a [`Table`] folds as no
    /// value.
    fn undecodable(topic: &TopicName, position: Position, error: &postcard::Error);
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("unconditional append conflicted")]
    Conflict(Conflict),
    #[error("event does not match its topic's type")]
    Decode(#[source] postcard::Error),
}

impl Transient for Error {
    fn is_transient(&self) -> bool {
        false
    }
}

/// An event's place in the one sequence of all topics, which goes on from the time in milliseconds
/// each time the database is opened.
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
    /// The position before the first event.
    pub const ZERO: Position = Position(0);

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

    fn try_from(bytes: &[u8]) -> Result<Hash, ParseError> {
        let refused = |_| ParseError::new("hash: 32 bytes", format!("{} bytes", bytes.len()));
        <[u8; 32]>::try_from(bytes).map(Hash).map_err(refused)
    }
}

impl fmt::Display for Hash {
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

    fn from_str(s: &str) -> Result<Hash, ParseError> {
        let hash = blake3::Hash::from_hex(s);
        let hash = hash.map_err(|error| ParseError::new("hash", s).with_source(error))?;
        Ok(Hash::from(hash))
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema,
)]
pub struct File {
    #[serde(with = "listed")]
    pub hash: Hash,
    pub size: u64,
}

/// An event, with its value as the bytes that were appended, or decoded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Record<V = Vec<u8>> {
    pub position: Position,
    pub key: Option<String>,
    pub value: Option<V>,
    pub file: Option<File>,
    pub by: Caller,
    /// Milliseconds since the Unix epoch, never less than that of the event before.
    #[serde(with = "instant")]
    pub time: u64,
    /// The event that this one answers or results from.
    pub cause: Option<Position>,
}

/// A hash as the WIT's `list<u8>`.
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

/// Milliseconds since the Unix epoch as `wasi:clocks`'s `instant`.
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

fn instant_of(time: u64) -> (i64, u32) {
    let seconds = i64::try_from(time / 1000).expect("a thousandth of a u64 fits an i64");
    let nanoseconds = u32::try_from(time % 1000).expect("below 1000") * 1_000_000;
    (seconds, nanoseconds)
}

/// Returns the milliseconds since the Unix epoch of an `instant` of `wasi:clocks`.
pub fn millis(seconds: i64, nanoseconds: u32) -> Result<u64, ParseError> {
    let refused = || ParseError::new("event time", format!("{seconds} s {nanoseconds} ns"));
    let whole = u64::try_from(seconds).map_err(|_| refused())?;
    (whole.checked_mul(1000))
        .and_then(|time| time.checked_add(u64::from(nanoseconds / 1_000_000)))
        .ok_or_else(refused)
}

impl Record {
    pub fn decode<V: DeserializeOwned>(self) -> Result<Record<V>, postcard::Error> {
        let value = self.value.as_deref().map(crate::decode).transpose()?;
        Ok(self.with_value(value))
    }
}

impl<V> Record<V> {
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

/// An event to append, with the bytes of its file, or the [`File`] that names them once they are
/// stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Put<B = File> {
    pub key: Option<String>,
    pub value: Option<Vec<u8>>,
    pub file: Option<B>,
    pub expected: Option<Expected>,
}

/// What a put requires of its key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Schema)]
pub enum Expected {
    /// The key has no event, or its newest is a removal.
    Absent,
    Newest(Position),
}

impl Expected {
    /// Returns what a key whose newest event with a value is at `newest` is expected to be.
    pub fn of(newest: Option<Position>) -> Expected {
        newest.map_or(Expected::Absent, Expected::Newest)
    }
}

impl<B> Put<B> {
    /// Returns the put of `event` as the newest of its key.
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

    /// Returns the put of `event`, which has no key.
    pub fn publish<E: crate::Event<Key = ()>>(event: &E) -> Put<B> {
        Put {
            key: None,
            value: Some(crate::encode(event)),
            file: None,
            expected: None,
        }
    }

    /// Returns the removal of `key`.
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

    /// Returns the put, appended only if its key is as `expected` ([`Table::expected`]).
    #[must_use]
    pub fn expected(self, expected: Expected) -> Put<B> {
        Put {
            expected: Some(expected),
            ..self
        }
    }

    #[must_use]
    pub fn file(self, file: B) -> Put<B> {
        Put {
            file: Some(file),
            ..self
        }
    }

    pub fn map_file<C>(self, f: impl FnOnce(B) -> C) -> Put<C> {
        Put {
            key: self.key,
            value: self.value,
            file: self.file.map(f),
            expected: self.expected,
        }
    }
}

/// A batch that is not appended, as the condition of one put does not hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Conflict {
    pub index: u32,
    pub newest: Option<Position>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Schema)]
pub enum Start {
    All,
    Newest,
    /// After the [`Page::next`] of the page before.
    After(Position),
}

/// Some of a topic's events, in order: at most 256, or 1 MiB of values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Page {
    pub events: Vec<Record>,
    pub next: Position,
    /// Whether the topic had no later event when the page was read.
    pub last: bool,
}

/// The newest event of each key of a topic, and the newest without a key.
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
    /// Returns the newest event of `key`, if it has a value.
    pub fn get(&self, key: &str) -> Option<&Record<V>> {
        self.keyed.get(key).filter(|event| event.value.is_some())
    }

    /// Returns the newest event without a key, then that of each key in order, of those that have a
    /// value.
    pub fn iter(&self) -> impl Iterator<Item = (Option<&str>, &Record<V>)> {
        let unkeyed = self.unkeyed.iter().map(|event| (None, event));
        let keyed = (self.keyed.iter()).map(|(key, event)| (Some(key.as_str()), event));
        unkeyed
            .chain(keyed)
            .filter(|(_, event)| event.value.is_some())
    }

    /// Returns the state of `key` as a put expects it ([`Put::expected`]).
    pub fn expected(&self, key: &str) -> Expected {
        Expected::of(self.keyed.get(key).map(|event| event.position))
    }

    /// Returns the position the table is folded to.
    pub fn position(&self) -> Position {
        self.position
    }

    /// Returns whether the table has held the whole state of its topic.
    pub fn is_complete(&self) -> bool {
        self.complete
    }
}

impl<V: DeserializeOwned> Table<V> {
    /// Folds the page after the last one folded.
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
    use crate::declaration::Declaration;
    use crate::kernel::Status;
    use crate::native::KERNEL;
    use crate::test::{CLOUD, VM, status};
    use crate::{Name, Placement};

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

    fn page(events: impl Into<Vec<Record>>, next: u64) -> Page {
        Page {
            events: events.into(),
            next: Position::from(next),
            last: true,
        }
    }

    #[test]
    fn a_table_is_the_fold_of_each_keys_newest_event() {
        let declaration = Declaration::default();
        let (cloud, vm) = (status(&declaration, &CLOUD), status(&declaration, &VM));
        let older = Status {
            serial: None,
            ..cloud.clone()
        };
        let first = Page {
            last: false,
            ..page(
                [
                    event(1, &CLOUD, Some(crate::encode(&older))),
                    event(2, &VM, Some(crate::encode(&vm))),
                ],
                2,
            )
        };
        let second = page(
            [
                event(5, &CLOUD, Some(crate::encode(&cloud))),
                event(6, &VM, None),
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
        assert_eq!(expected(&VM), Expected::Absent);
        assert_eq!(table.position(), Position::from(9));
    }

    #[test]
    fn a_value_of_another_type_binds_its_key_to_none_and_keeps_its_position() {
        let mut table = Table::<Status>::default();
        let status = crate::encode(&status(&Declaration::default(), &CLOUD));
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
            ReadFile 6a8e4bd66a6422bb
            Expected 7fbefeeb335a33d2
            Conflict c41715d7ecd23734
            Start 6c10467ae7591d8e
        "#]]
        .assert_eq(&schemas!(Append, Next, ReadFile, Expected, Conflict, Start));
    }
}
