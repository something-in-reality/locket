//! The store: `log`'s events and consumer groups in redb, answered synchronously.
//!
//! Each request is answered in one transaction, which also authorizes it against the newest
//! declaration the store holds. Seven tables:
//!
//! | Table | Key | Value | Holds |
//! |---|---|---|---|
//! | `events` | offset | an [`Entry`], postcard | Every event, in the one sequence |
//! | `topics` | (topic, offset) | | Each topic's offsets |
//! | `keys` | (topic, key) | offset | Each key's newest event, a removal included |
//! | `shards` | (topic, shard, offset) | | Each shard's offsets |
//! | `positions` | (group, topic, shard) | (next, attempts, due) | Each consumer group's position |
//! | `blobs` | hash | count | The number of keys whose newest event names each blob |
//! | `pins` | hash | offset | The blobs whose pin `blob` has not been told of since the event at the offset changed it |
//!
//! The next offset is one past the last of `events`. A key's shard is a hash of its bytes, modulo
//! [`SHARD_COUNT`]; the shards of a topic are dealt to a group's replicas in the order the
//! declaration names their hosts. A group's position in a shard is the offset its events are
//! committed below, the retries of the event there, and the time before which it is held.

use std::collections::BTreeSet;
use std::ops::Bound;
use std::path::Path;

use locket::declaration::{Declaration, Hosts};
use locket::log::{Conflict, DeadLetter, Expected, Record, Request, Response};
use locket::{Blob, Event as _, Hash, Interface, Placement, Principal, decode, encode};
use redb::{
    Database, ReadableDatabase as _, ReadableTable, Table, TableDefinition, WriteTransaction,
};
use serde::{Deserialize, Serialize};

/// Every event, by offset.
const EVENTS: TableDefinition<'_, u64, &[u8]> = TableDefinition::new("events");
/// Each topic's offsets.
const TOPICS: TableDefinition<'_, (&str, u64), ()> = TableDefinition::new("topics");
/// The offset of each key's newest event.
const KEYS: TableDefinition<'_, (&str, &[u8]), u64> = TableDefinition::new("keys");
/// Each shard's offsets.
const SHARDS: TableDefinition<'_, (&str, u32, u64), ()> = TableDefinition::new("shards");
/// Each consumer group's position in each shard of a topic.
const POSITIONS: TableDefinition<'_, (&str, &str, u32), (u64, u32, u64)> =
    TableDefinition::new("positions");
/// The number of keys whose newest event names each blob.
const BLOBS: TableDefinition<'_, &[u8; 32], u64> = TableDefinition::new("blobs");
/// The blobs whose pin is still to be sent, with the offset of the event that changed it.
const PINS: TableDefinition<'_, &[u8; 32], u64> = TableDefinition::new("pins");

/// The number of shards of every topic.
pub(crate) const SHARD_COUNT: u32 = 16;

/// The wait before the first retry of an event, in nanoseconds.
const BACKOFF: u64 = 1_000_000_000;

/// The longest wait before a retry, in nanoseconds.
const BACKOFF_CAP: u64 = 300_000_000_000;

/// Why the store answers no response.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    /// The request is refused, or names nothing the store holds.
    #[error(transparent)]
    Request(#[from] locket::Error),
    /// The database failed.
    #[error("store failed")]
    Store(#[from] redb::Error),
}

/// Implements `From` for each of redb's errors, through [`redb::Error`].
macro_rules! from_redb {
    ($($error:ty),*) => {$(
        impl From<$error> for Error {
            fn from(error: $error) -> Error {
                Error::Store(error.into())
            }
        }
    )*};
}

from_redb!(
    redb::DatabaseError,
    redb::TransactionError,
    redb::TableError,
    redb::StorageError,
    redb::CommitError
);

impl From<Error> for locket::Error {
    fn from(error: Error) -> locket::Error {
        match error {
            Error::Request(error) => error,
            Error::Store(error) => locket::Error::Retry(format!("store failed: {error}")),
        }
    }
}

/// What the store answers a request with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The response, and the topic the request appended an event to.
    Done {
        /// The response.
        response: Response,
        /// The topic of the event appended, if one was.
        appended: Option<String>,
    },
    /// Nothing yet: the request is answered again after an append to one of `topics`, or at
    /// `until`.
    Wait {
        /// The topics whose next append may answer it.
        topics: Vec<String>,
        /// The time, in nanoseconds since the Unix epoch, a held event is due.
        until: Option<u64>,
    },
}

/// The blobs whose pin `blob` is still to be told of.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Pins {
    /// The blobs a newest event names.
    pub(crate) pin: Vec<Hash>,
    /// The blobs no newest event names.
    pub(crate) unpin: Vec<Hash>,
    /// Each blob, with the offset of the event that last changed its pin.
    marks: Vec<(Hash, u64)>,
}

impl Pins {
    /// Returns whether no pin is to be sent.
    pub(crate) fn is_empty(&self) -> bool {
        self.marks.is_empty()
    }
}

/// An event as `events` holds it, beside its offset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    topic: String,
    time: u64,
    author: Principal,
    key: Vec<u8>,
    value: Option<Vec<u8>>,
    blobs: Vec<Blob>,
}

impl Entry {
    /// Returns the entry as the record at `offset`.
    fn record(self, offset: u64) -> Record {
        Record {
            offset,
            time: self.time,
            author: self.author,
            key: self.key,
            value: self.value,
            blobs: self.blobs,
        }
    }
}

/// A consumer group's position in one shard of a topic.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Position {
    /// The offset the shard's events are committed below.
    next: u64,
    /// The retries of the shard's first uncommitted event.
    attempts: u32,
    /// The time before which that event is held, in nanoseconds since the Unix epoch.
    due: u64,
}

/// The database of `log`.
pub(crate) struct Store(Database);

impl Store {
    /// Opens the database at `path`, creating it and its tables where absent.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`] where the database fails to open.
    pub(crate) fn open(path: &Path) -> Result<Store, Error> {
        let database = Database::create(path)?;
        let transaction = database.begin_write()?;
        drop(Tables::open(&transaction)?);
        transaction.commit()?;
        Ok(Store(database))
    }

    /// Answers `request` from `principal` at the time `now`, in nanoseconds since the Unix
    /// epoch.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Request`] where the request is refused, and [`Error::Store`] where the
    /// database fails.
    pub(crate) fn handle(
        &self,
        principal: &Principal,
        request: &Request,
        now: u64,
    ) -> Result<Outcome, Error> {
        match request {
            Request::Append { topic, key, value, blobs, expected } => {
                let entry = Entry {
                    topic: topic.clone(),
                    time: now,
                    author: principal.clone(),
                    key: key.clone(),
                    value: value.clone(),
                    blobs: blobs.clone(),
                };
                self.append(entry, *expected)
            }
            Request::Get { topic, key } => {
                self.get(principal, topic, key).map(|record| done(Response::Record(record)))
            }
            Request::List { topic, after, limit } => self
                .list(principal, topic, after.as_deref(), *limit)
                .map(|records| done(Response::Records(records))),
            Request::Range { topic, after, limit, wait } => {
                let records = self.range(principal, topic, *after, *limit)?;
                Ok(if records.is_empty() && *wait && *limit > 0 {
                    Outcome::Wait { topics: vec![topic.clone()], until: None }
                } else {
                    done(Response::Records(records))
                })
            }
            Request::Poll { topic, limit } => self.poll(principal, topic, *limit, now),
            Request::Commit { topic, offset, result } => {
                self.commit(principal, topic, *offset, result, now)
            }
        }
    }

    /// Returns the blobs whose pin is still to be sent.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`] where the database fails.
    pub(crate) fn pins(&self) -> Result<Pins, Error> {
        let transaction = self.0.begin_read()?;
        let blobs = transaction.open_table(BLOBS)?;
        let pending = transaction.open_table(PINS)?;
        let mut pins = Pins::default();
        for item in pending.range::<&[u8; 32]>(..)? {
            let (hash, mark) = item?;
            let hash = Hash(*hash.value());
            if blobs.get(&hash.0)?.is_some() {
                pins.pin.push(hash);
            } else {
                pins.unpin.push(hash);
            }
            pins.marks.push((hash, mark.value()));
        }
        Ok(pins)
    }

    /// Records `pins` as sent: each blob whose pin no event has changed since they were read.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`] where the database fails.
    pub(crate) fn settle(&self, pins: &Pins) -> Result<(), Error> {
        let transaction = self.0.begin_write()?;
        {
            let mut table = transaction.open_table(PINS)?;
            for (hash, mark) in &pins.marks {
                if table.get(&hash.0)?.map(|stored| stored.value()) == Some(*mark) {
                    table.remove(&hash.0)?;
                }
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// Appends `entry` where its key's newest event is as `expected`.
    fn append(&self, entry: Entry, expected: Expected) -> Result<Outcome, Error> {
        let transaction = self.0.begin_write()?;
        let offset = {
            let mut tables = Tables::open(&transaction)?;
            let (author, topic) = (&entry.author, entry.topic.as_str());
            authorize(&tables.keys, &tables.events, author, topic, Interface::Producer)?;
            let newest = tables
                .keys
                .get((topic, entry.key.as_slice()))?
                .map(|offset| offset.value());
            let holds = match (expected, newest) {
                (Expected::Any, _) | (Expected::Absent, None) => true,
                (Expected::Absent, Some(offset)) => {
                    stored(&tables.events, offset)?.value.is_none()
                }
                (Expected::At(at), newest) => newest == Some(at),
            };
            if !holds {
                return Ok(done(Response::Conflict(Conflict(newest))));
            }
            tables.write(&entry)?
        };
        transaction.commit()?;
        Ok(Outcome::Done { response: Response::Appended(offset), appended: Some(entry.topic) })
    }

    /// Returns the newest event of `key`.
    fn get(
        &self,
        principal: &Principal,
        topic: &str,
        key: &[u8],
    ) -> Result<Option<Record>, Error> {
        let transaction = self.0.begin_read()?;
        let (events, keys) = (transaction.open_table(EVENTS)?, transaction.open_table(KEYS)?);
        authorize(&keys, &events, principal, topic, Interface::Reader)?;
        Ok(newest(&keys, &events, topic, key)?.map(|(offset, entry)| entry.record(offset)))
    }

    /// Returns the newest event of each key after `after` that holds one, at most `limit`: a key
    /// whose newest event removes it is skipped.
    fn list(
        &self,
        principal: &Principal,
        topic: &str,
        after: Option<&[u8]>,
        limit: u32,
    ) -> Result<Vec<Record>, Error> {
        let transaction = self.0.begin_read()?;
        let (events, keys) = (transaction.open_table(EVENTS)?, transaction.open_table(KEYS)?);
        authorize(&keys, &events, principal, topic, Interface::Reader)?;
        let start = after.map_or(Bound::Included((topic, &[][..])), |after| {
            Bound::Excluded((topic, after))
        });
        let mut records = Vec::new();
        for item in keys.range((start, Bound::Unbounded))? {
            if records.len() == limit as usize {
                break;
            }
            let (key, offset) = item?;
            if key.value().0 != topic {
                break;
            }
            let offset = offset.value();
            let entry = stored(&events, offset)?;
            if entry.value.is_some() {
                records.push(entry.record(offset));
            }
        }
        Ok(records)
    }

    /// Returns the events of `topic` after `after`, at most `limit`.
    fn range(
        &self,
        principal: &Principal,
        topic: &str,
        after: Option<u64>,
        limit: u32,
    ) -> Result<Vec<Record>, Error> {
        let transaction = self.0.begin_read()?;
        let (events, keys) = (transaction.open_table(EVENTS)?, transaction.open_table(KEYS)?);
        authorize(&keys, &events, principal, topic, Interface::Reader)?;
        let start =
            after.map_or(Bound::Included((topic, 0)), |after| Bound::Excluded((topic, after)));
        let end = Bound::Included((topic, u64::MAX));
        let topics = transaction.open_table(TOPICS)?;
        let mut records = Vec::new();
        for item in topics.range((start, end))?.take(limit as usize) {
            let offset = item?.0.value().1;
            records.push(stored(&events, offset)?.record(offset));
        }
        Ok(records)
    }

    /// Returns the next uncommitted events of the shards of `topic` dealt to the sender, oldest
    /// first, at most `limit`; or what to wait for where there are none.
    fn poll(
        &self,
        principal: &Principal,
        topic: &str,
        limit: u32,
        now: u64,
    ) -> Result<Outcome, Error> {
        let transaction = self.0.begin_read()?;
        let (events, keys) = (transaction.open_table(EVENTS)?, transaction.open_table(KEYS)?);
        let (group, shards) = consumer(&keys, &events, principal, topic)?;
        let offsets = transaction.open_table(SHARDS)?;
        let positions = transaction.open_table(POSITIONS)?;
        let mut taken = Vec::new();
        let mut until: Option<u64> = None;
        for shard in shards {
            let position = position(&positions, group, topic, shard)?;
            if position.due > now {
                until = Some(until.map_or(position.due, |until| until.min(position.due)));
                continue;
            }
            let range = (topic, shard, position.next)..=(topic, shard, u64::MAX);
            for item in offsets.range(range)?.take(limit as usize) {
                taken.push(item?.0.value().2);
            }
        }
        taken.sort_unstable();
        taken.truncate(limit as usize);
        if taken.is_empty() && limit > 0 {
            let topics = vec![topic.to_owned(), Declaration::TOPIC.to_owned()];
            return Ok(Outcome::Wait { topics, until });
        }
        let records = taken
            .into_iter()
            .map(|offset| Ok(stored(&events, offset)?.record(offset)))
            .collect::<Result<_, Error>>()?;
        Ok(done(Response::Records(records)))
    }

    /// Commits the event at `offset` of `topic` for the sender's group with `result`, where it
    /// is the first uncommitted event of its shard; a commit of any other event changes nothing.
    fn commit(
        &self,
        principal: &Principal,
        topic: &str,
        offset: u64,
        result: &locket::Result<()>,
        now: u64,
    ) -> Result<Outcome, Error> {
        let transaction = self.0.begin_write()?;
        let appended = {
            let mut tables = Tables::open(&transaction)?;
            let (group, _) = consumer(&tables.keys, &tables.events, principal, topic)?;
            let event = tables
                .events
                .get(offset)?
                .map(|bytes| decode::<Entry>(bytes.value()))
                .transpose()?
                .filter(|entry| entry.topic == topic)
                .ok_or_else(|| {
                    locket::Error::Reject(format!("`{topic}` holds no event at offset {offset}"))
                })?;
            let shard = shard(&event.key);
            let mut position = position(&tables.positions, group, topic, shard)?;
            let first = tables
                .shards
                .range((topic, shard, position.next)..=(topic, shard, u64::MAX))?
                .next()
                .transpose()?
                .map(|(key, _)| key.value().2);
            if first != Some(offset) {
                return Ok(done(Response::Committed));
            }
            let appended = match result {
                Ok(()) => {
                    position = Position { next: offset + 1, ..Position::default() };
                    None
                }
                Err(locket::Error::Retry(_)) => {
                    position.attempts = position.attempts.saturating_add(1);
                    position.due = now.saturating_add(backoff(position.attempts));
                    None
                }
                Err(locket::Error::Reject(reason)) => {
                    let letter = DeadLetter {
                        group: group.to_owned(),
                        topic: topic.to_owned(),
                        offset,
                        reason: reason.clone(),
                    };
                    tables.write(&Entry {
                        topic: DeadLetter::TOPIC.to_owned(),
                        time: now,
                        author: principal.clone(),
                        key: encode(&letter.key()),
                        value: Some(encode(&letter)),
                        blobs: Vec::new(),
                    })?;
                    position = Position { next: offset + 1, ..Position::default() };
                    Some(DeadLetter::TOPIC.to_owned())
                }
            };
            let Position { next, attempts, due } = position;
            tables.positions.insert((group, topic, shard), (next, attempts, due))?;
            appended
        };
        transaction.commit()?;
        Ok(Outcome::Done { response: Response::Committed, appended })
    }
}

/// The tables, open in a write transaction.
struct Tables<'t> {
    events: Table<'t, u64, &'static [u8]>,
    topics: Table<'t, (&'static str, u64), ()>,
    keys: Table<'t, (&'static str, &'static [u8]), u64>,
    shards: Table<'t, (&'static str, u32, u64), ()>,
    positions: Table<'t, (&'static str, &'static str, u32), (u64, u32, u64)>,
    blobs: Table<'t, &'static [u8; 32], u64>,
    pins: Table<'t, &'static [u8; 32], u64>,
}

impl<'t> Tables<'t> {
    /// Opens each table in `transaction`, creating it where absent.
    fn open(transaction: &'t WriteTransaction) -> Result<Tables<'t>, Error> {
        Ok(Tables {
            events: transaction.open_table(EVENTS)?,
            topics: transaction.open_table(TOPICS)?,
            keys: transaction.open_table(KEYS)?,
            shards: transaction.open_table(SHARDS)?,
            positions: transaction.open_table(POSITIONS)?,
            blobs: transaction.open_table(BLOBS)?,
            pins: transaction.open_table(PINS)?,
        })
    }

    /// Stores `entry` at the next offset as its key's newest event, counts the blobs it names
    /// and those its key's previous newest no longer does, and returns its offset.
    fn write(&mut self, entry: &Entry) -> Result<u64, Error> {
        let offset = self.events.last()?.map_or(0, |(offset, _)| offset.value() + 1);
        let (topic, key) = (entry.topic.as_str(), entry.key.as_slice());
        let previous = self.keys.insert((topic, key), offset)?.map(|offset| offset.value());
        let named = match previous {
            Some(previous) => hashes(&stored(&self.events, previous)?.blobs),
            None => BTreeSet::new(),
        };
        let names = hashes(&entry.blobs);
        for hash in names.difference(&named) {
            let count = self.blobs.get(&hash.0)?.map_or(0, |count| count.value());
            self.blobs.insert(&hash.0, count + 1)?;
            if count == 0 {
                self.pins.insert(&hash.0, offset)?;
            }
        }
        for hash in named.difference(&names) {
            let count = self.blobs.get(&hash.0)?.map_or(0, |count| count.value());
            if count > 1 {
                self.blobs.insert(&hash.0, count - 1)?;
            } else {
                self.blobs.remove(&hash.0)?;
                self.pins.insert(&hash.0, offset)?;
            }
        }
        self.events.insert(offset, encode(entry).as_slice())?;
        self.topics.insert((topic, offset), ())?;
        self.shards.insert((topic, shard(key), offset), ())?;
        Ok(offset)
    }
}

/// Returns `response` with no event appended.
fn done(response: Response) -> Outcome {
    Outcome::Done { response, appended: None }
}

/// Returns the shard of the key whose encoding is `key`.
pub(crate) fn shard(key: &[u8]) -> u32 {
    let [a, b, c, d, ..] = *blake3::hash(key).as_bytes();
    u32::from_le_bytes([a, b, c, d]) % SHARD_COUNT
}

/// Returns the wait before the retry that follows `attempts` retries, in nanoseconds: doubling
/// from [`BACKOFF`] up to [`BACKOFF_CAP`].
pub(crate) fn backoff(attempts: u32) -> u64 {
    (BACKOFF << attempts.saturating_sub(1).min(16)).min(BACKOFF_CAP)
}

/// Returns the distinct hashes of `blobs`.
fn hashes(blobs: &[Blob]) -> BTreeSet<Hash> {
    blobs.iter().map(|blob| blob.hash).collect()
}

/// Returns the event at `offset`, which an index of the store names.
fn stored(events: &impl ReadableTable<u64, &'static [u8]>, offset: u64) -> Result<Entry, Error> {
    let bytes = events.get(offset)?.expect("an index names only stored events");
    Ok(decode(bytes.value())?)
}

/// Returns the newest event of `key` on `topic`, with its offset.
fn newest(
    keys: &impl ReadableTable<(&'static str, &'static [u8]), u64>,
    events: &impl ReadableTable<u64, &'static [u8]>,
    topic: &str,
    key: &[u8],
) -> Result<Option<(u64, Entry)>, Error> {
    let Some(offset) = keys.get((topic, key))?.map(|offset| offset.value()) else {
        return Ok(None);
    };
    Ok(Some((offset, stored(events, offset)?)))
}

/// Returns the newest declaration the store holds, or `None` where it holds none or its newest
/// removes it.
fn declaration(
    keys: &impl ReadableTable<(&'static str, &'static [u8]), u64>,
    events: &impl ReadableTable<u64, &'static [u8]>,
) -> Result<Option<Declaration>, Error> {
    let newest = newest(keys, events, Declaration::TOPIC, &encode(&()))?;
    let value = newest.and_then(|(_, entry)| entry.value);
    Ok(value.as_deref().map(decode).transpose()?)
}

/// Checks that `principal` may use `interface` of `topic`: the operator always, anyone else as
/// the newest declaration authorizes.
fn authorize(
    keys: &impl ReadableTable<(&'static str, &'static [u8]), u64>,
    events: &impl ReadableTable<u64, &'static [u8]>,
    principal: &Principal,
    topic: &str,
    interface: Interface,
) -> Result<(), Error> {
    let authorized = *principal == Principal::Operator
        || declaration(keys, events)?
            .is_some_and(|declaration| declaration.authorizes(principal, topic, interface));
    if authorized { Ok(()) } else { Err(refusal(principal, topic, interface)) }
}

/// Returns the sender's consumer group and the shards of `topic` dealt to its replica, once the
/// newest declaration authorizes it to consume `topic`.
fn consumer<'p>(
    keys: &impl ReadableTable<(&'static str, &'static [u8]), u64>,
    events: &impl ReadableTable<u64, &'static [u8]>,
    principal: &'p Principal,
    topic: &str,
) -> Result<(&'p str, Vec<u32>), Error> {
    let Principal::Component(placement) = principal else {
        return Err(locket::Error::Reject(format!("`{principal}` is in no consumer group")).into());
    };
    let declaration = declaration(keys, events)?
        .filter(|declaration| declaration.authorizes(principal, topic, Interface::Consumer))
        .ok_or_else(|| refusal(principal, topic, Interface::Consumer))?;
    Ok((placement.component.as_str(), dealt(&declaration, placement)))
}

/// Returns the shards dealt to `placement`'s replica: those whose number modulo the count of the
/// component's hosts is the place of its host among them.
fn dealt(declaration: &Declaration, placement: &Placement) -> Vec<u32> {
    let hosts = match declaration.components.get(&placement.component).map(|c| &c.hosts) {
        Some(Hosts::Named(hosts)) => hosts,
        Some(Hosts::Operator) | None => return Vec::new(),
    };
    let Some(replica) = hosts.iter().position(|host| *host == placement.host) else {
        return Vec::new();
    };
    (0..SHARD_COUNT).filter(|shard| *shard as usize % hosts.len() == replica).collect()
}

/// Returns `group`'s position in `shard` of `topic`.
fn position(
    positions: &impl ReadableTable<(&'static str, &'static str, u32), (u64, u32, u64)>,
    group: &str,
    topic: &str,
    shard: u32,
) -> Result<Position, Error> {
    Ok(positions
        .get((group, topic, shard))?
        .map(|position| {
            let (next, attempts, due) = position.value();
            Position { next, attempts, due }
        })
        .unwrap_or_default())
}

/// Returns the refusal of `principal`'s use of `interface` of `topic`.
fn refusal(principal: &Principal, topic: &str, interface: Interface) -> Error {
    locket::Error::Reject(format!("`{principal}` may not use `{topic}/{interface}`")).into()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use locket::declaration::{Component, Grants, Host, Line, Platform, Source};
    use locket::log::Request as R;

    use super::*;

    /// The topic the tests write.
    const NOTES: &str = "test:notes@1";

    /// The time every request is sent at, unless a test names another.
    const NOW: u64 = 1_700_000_000_000_000_000;

    /// Returns a new store in a directory of its own.
    fn store() -> (tempfile::TempDir, Store) {
        let directory = tempfile::tempdir().expect("a directory");
        let store = Store::open(&directory.path().join("log.redb")).expect("the store opens");
        (directory, store)
    }

    /// Returns the principal of `component` on `host`.
    fn component(component: &str, host: &str) -> Principal {
        Principal::Component(Placement { component: component.into(), host: host.into() })
    }

    /// Returns the response `store` answers `request` from `principal` with at `now`.
    fn answer_at(store: &Store, principal: &Principal, request: &Request, now: u64) -> Response {
        match store.handle(principal, request, now).expect("the request is answered") {
            Outcome::Done { response, .. } => response,
            outcome @ Outcome::Wait { .. } => panic!("the request waits: {outcome:?}"),
        }
    }

    /// Returns the response `store` answers `request` from `principal` with.
    fn answer(store: &Store, principal: &Principal, request: &Request) -> Response {
        answer_at(store, principal, request, NOW)
    }

    /// Returns the request that appends `value` as `key`'s on `topic`, naming `blobs`.
    fn append(topic: &str, key: &str, value: Option<&str>, blobs: &[Hash]) -> Request {
        let blobs = blobs
            .iter()
            .map(|hash| Blob { hash: *hash, size: 1, media_type: "text/plain".into() })
            .collect();
        R::Append {
            topic: topic.into(),
            key: encode(key),
            value: value.map(encode),
            blobs,
            expected: Expected::Any,
        }
    }

    /// Appends `value` as `key`'s on `topic` from `principal`, and returns its offset.
    fn put(store: &Store, principal: &Principal, topic: &str, key: &str, value: &str) -> u64 {
        match answer(store, principal, &append(topic, key, Some(value), &[])) {
            Response::Appended(offset) => offset,
            other => panic!("the append is refused: {other:?}"),
        }
    }

    /// Returns the records of a response.
    fn records(response: Response) -> Vec<Record> {
        match response {
            Response::Records(records) => records,
            other => panic!("not records: {other:?}"),
        }
    }

    /// Returns the offsets of a response's records.
    fn offsets(response: Response) -> Vec<u64> {
        records(response).iter().map(|record| record.offset).collect()
    }

    /// Returns the refusal `store` answers `request` from `principal` with.
    fn refused(store: &Store, principal: &Principal, request: &Request) -> String {
        match store.handle(principal, request, NOW) {
            Err(Error::Request(locket::Error::Reject(reason))) => reason,
            other => panic!("the request is not refused: {other:?}"),
        }
    }

    /// Returns a declaration of the hosts `a` and `b`, `log` on `a`, and each of `components`
    /// with its hosts and the interfaces of [`NOTES`] it imports.
    fn declaration(components: &[(&str, &[&str], &[Interface])]) -> Declaration {
        let host =
            Host { id: [0; 32], platform: Platform::X86_64Linux, system: None, machine: None };
        let component = |hosts: &[&str], world: Vec<Line>| Component {
            source: Source::Blob(Blob {
                hash: Hash([0; 32]),
                size: 0,
                media_type: "application/wasm".into(),
            }),
            world,
            hosts: Hosts::Named(hosts.iter().map(|host| (*host).to_owned()).collect()),
            names: Vec::new(),
            access: Vec::new(),
            settings: BTreeMap::new(),
            grants: Grants::default(),
            memory: 0,
        };
        let log = Line { package: "locket:log@1".into(), interface: Interface::Handler };
        let mut declared = BTreeMap::from([("log".to_owned(), component(&["a"], vec![log]))]);
        for (name, hosts, interfaces) in components {
            let world = interfaces
                .iter()
                .map(|interface| Line { package: NOTES.into(), interface: *interface })
                .collect();
            declared.insert((*name).to_owned(), component(hosts, world));
        }
        Declaration {
            locket: "test".into(),
            hosts: BTreeMap::from([("a".into(), host.clone()), ("b".into(), host)]),
            components: declared,
            issuers: Vec::new(),
        }
    }

    /// Appends `declared` as the operator.
    fn declare(store: &Store, declared: &Declaration) {
        let request = R::Append {
            topic: Declaration::TOPIC.into(),
            key: encode(&()),
            value: Some(encode(declared)),
            blobs: Vec::new(),
            expected: Expected::Any,
        };
        assert!(matches!(answer(store, &Principal::Operator, &request), Response::Appended(_)));
    }

    /// Returns a store that declares `writer` producing [`NOTES`] on `a`, `reader` reading it on
    /// `b`, and `worker` consuming it on `a` and `b`.
    fn declared() -> (tempfile::TempDir, Store) {
        let (directory, store) = store();
        declare(
            &store,
            &declaration(&[
                ("writer", &["a"], &[Interface::Producer]),
                ("reader", &["b"], &[Interface::Reader]),
                ("worker", &["a", "b"], &[Interface::Consumer]),
            ]),
        );
        (directory, store)
    }

    /// Returns `count` keys whose shards are dealt to the replica of `worker` on `host`.
    fn keys_of(host: &str, count: usize) -> Vec<String> {
        let replica = usize::from(host == "b");
        (0..)
            .map(|n: u32| n.to_string())
            .filter(|key| shard(&encode(key.as_str())) as usize % 2 == replica)
            .take(count)
            .collect()
    }

    /// Returns the poll request for [`NOTES`].
    fn poll(limit: u32) -> Request {
        R::Poll { topic: NOTES.into(), limit }
    }

    /// Returns the commit request of `offset` of [`NOTES`].
    fn commit(offset: u64, result: locket::Result<()>) -> Request {
        R::Commit { topic: NOTES.into(), offset, result }
    }

    // Offsets are one sequence across topics; each event is stamped with its author and time.
    #[test]
    fn appends_take_one_sequence_across_topics() {
        let (_directory, store) = store();
        let operator = Principal::Operator;
        assert_eq!(put(&store, &operator, NOTES, "one", "1"), 0);
        assert_eq!(put(&store, &operator, "test:other@1", "one", "1"), 1);
        assert_eq!(put(&store, &operator, NOTES, "two", "2"), 2);

        let range = R::Range { topic: NOTES.into(), after: None, limit: 10, wait: false };
        let notes = records(answer(&store, &operator, &range));
        assert_eq!(notes.iter().map(|record| record.offset).collect::<Vec<_>>(), [0, 2]);
        assert_eq!(notes[1].author, Principal::Operator);
        assert_eq!(notes[1].time, NOW);
        assert_eq!(notes[1].key, encode("two"));
        assert_eq!(notes[1].value, Some(encode("2")));

        let after = R::Range { topic: NOTES.into(), after: Some(0), limit: 10, wait: false };
        assert_eq!(offsets(answer(&store, &operator, &after)), [2]);
        let limited = R::Range { topic: NOTES.into(), after: None, limit: 1, wait: false };
        assert_eq!(offsets(answer(&store, &operator, &limited)), [0]);
    }

    // The events outlive the store that wrote them, and the sequence continues after them.
    #[test]
    fn events_outlive_the_store() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("log.redb");
        let store = Store::open(&path).expect("the store opens");
        put(&store, &Principal::Operator, NOTES, "one", "1");
        drop(store);

        let store = Store::open(&path).expect("the store opens again");
        let get = R::Get { topic: NOTES.into(), key: encode("one") };
        let Response::Record(Some(record)) = answer(&store, &Principal::Operator, &get) else {
            panic!("the key holds its event");
        };
        assert_eq!(record.value, Some(encode("1")));
        assert_eq!(put(&store, &Principal::Operator, NOTES, "two", "2"), 1);
    }

    // `Get` returns a key's newest event, a removal included; `List` the newest event of each key
    // that holds one, in key order, a removed key neither returned nor counted.
    #[test]
    fn keys_hold_their_newest_event() {
        let (_directory, store) = store();
        let operator = Principal::Operator;
        put(&store, &operator, NOTES, "b", "1");
        put(&store, &operator, NOTES, "a", "2");
        put(&store, &operator, NOTES, "b", "3");
        put(&store, &operator, "test:other@1", "c", "4");
        answer(&store, &operator, &append(NOTES, "a", None, &[]));
        put(&store, &operator, NOTES, "c", "5");

        let get = |key: &str| {
            let request = R::Get { topic: NOTES.into(), key: encode(key) };
            match answer(&store, &operator, &request) {
                Response::Record(record) => record.map(|record| (record.offset, record.value)),
                other => panic!("not a record: {other:?}"),
            }
        };
        assert_eq!(get("b"), Some((2, Some(encode("3")))));
        assert_eq!(get("a"), Some((4, None)));
        assert_eq!(get("z"), None);

        let list = |after: Option<&str>, limit| {
            let request = R::List { topic: NOTES.into(), after: after.map(encode), limit };
            offsets(answer(&store, &operator, &request))
        };
        assert_eq!(list(None, 10), [2, 5]);
        assert_eq!(list(None, 1), [2]);
        assert_eq!(list(Some("a"), 10), [2, 5]);
        assert_eq!(list(Some("b"), 10), [5]);
        assert_eq!(list(Some("c"), 10), Vec::<u64>::new());
        assert_eq!(list(None, 0), Vec::<u64>::new());
    }

    // An append happens only where its key's newest event is as expected.
    #[test]
    fn appends_check_the_expected_newest() {
        let (_directory, store) = store();
        let operator = Principal::Operator;
        let expecting = |key: &str, value: Option<&str>, expected| R::Append {
            topic: NOTES.into(),
            key: encode(key),
            value: value.map(encode),
            blobs: Vec::new(),
            expected,
        };
        let absent = expecting("k", Some("1"), Expected::Absent);
        assert_eq!(answer(&store, &operator, &absent), Response::Appended(0));
        assert_eq!(answer(&store, &operator, &absent), Response::Conflict(Conflict(Some(0))));
        let at = |offset| expecting("k", Some("2"), Expected::At(offset));
        assert_eq!(answer(&store, &operator, &at(5)), Response::Conflict(Conflict(Some(0))));
        assert_eq!(answer(&store, &operator, &at(0)), Response::Appended(1));
        let new = expecting("new", Some("1"), Expected::At(0));
        assert_eq!(answer(&store, &operator, &new), Response::Conflict(Conflict(None)));

        let removal = expecting("k", None, Expected::At(1));
        assert_eq!(answer(&store, &operator, &removal), Response::Appended(2));
        assert_eq!(answer(&store, &operator, &absent), Response::Appended(3));
    }

    // A range with nothing after `after` waits for the topic where asked to, and only then.
    #[test]
    fn ranges_wait_for_the_next_append() {
        let (_directory, store) = store();
        let operator = Principal::Operator;
        put(&store, &operator, NOTES, "k", "1");
        let range = |wait, limit| R::Range { topic: NOTES.into(), after: Some(0), limit, wait };
        assert_eq!(
            store.handle(&operator, &range(true, 10), NOW).expect("answered"),
            Outcome::Wait { topics: vec![NOTES.into()], until: None }
        );
        assert_eq!(answer(&store, &operator, &range(false, 10)), Response::Records(Vec::new()));
        assert_eq!(answer(&store, &operator, &range(true, 0)), Response::Records(Vec::new()));
        let outcome = store.handle(&operator, &append(NOTES, "k", Some("2"), &[]), NOW);
        assert_eq!(
            outcome.expect("answered"),
            Outcome::Done { response: Response::Appended(1), appended: Some(NOTES.into()) }
        );
        assert_eq!(offsets(answer(&store, &operator, &range(true, 10))), [1]);
    }

    // With no declaration only the operator is authorized; with one, each principal as it says.
    #[test]
    fn requests_are_authorized_by_the_newest_declaration() {
        let (_directory, store) = store();
        let writer = component("writer", "a");
        let note = append(NOTES, "k", Some("1"), &[]);
        assert_eq!(
            refused(&store, &writer, &note),
            "`component:writer@a` may not use `test:notes@1/producer`"
        );
        let declared = declaration(&[
            ("writer", &["a"], &[Interface::Producer]),
            ("reader", &["b"], &[Interface::Reader]),
        ]);
        declare(&store, &declared);

        assert!(matches!(answer(&store, &writer, &note), Response::Appended(_)));
        let get = R::Get { topic: NOTES.into(), key: encode("k") };
        assert_eq!(
            refused(&store, &writer, &get),
            "`component:writer@a` may not use `test:notes@1/reader`"
        );
        let reader = component("reader", "b");
        assert!(matches!(answer(&store, &reader, &get), Response::Record(Some(_))));
        refused(&store, &component("reader", "a"), &get);
        let other = R::Get { topic: "test:other@1".into(), key: encode("k") };
        refused(&store, &reader, &other);

        let host = Principal::Host("a".into());
        let declaration = R::Get { topic: Declaration::TOPIC.into(), key: encode(&()) };
        assert!(matches!(answer(&store, &host, &declaration), Response::Record(Some(_))));
        refused(&store, &host, &get);
        refused(&store, &Principal::Anonymous, &get);
        assert!(matches!(answer(&store, &Principal::Operator, &get), Response::Record(Some(_))));
        assert_eq!(
            refused(&store, &Principal::Operator, &poll(1)),
            "`operator` is in no consumer group"
        );
    }

    // A topic's shards are dealt across a group's replicas: each takes its keys' events, in order.
    #[test]
    fn replicas_take_the_events_of_their_shards() {
        let (_directory, store) = declared();
        let writer = component("writer", "a");
        let (keys_a, keys_b) = (keys_of("a", 3), keys_of("b", 3));
        let mut expected_a = Vec::new();
        let mut expected_b = Vec::new();
        for (key_a, key_b) in keys_a.iter().zip(&keys_b) {
            expected_a.push(put(&store, &writer, NOTES, key_a, "a"));
            expected_b.push(put(&store, &writer, NOTES, key_b, "b"));
        }
        let (a, b) = (component("worker", "a"), component("worker", "b"));
        assert_eq!(offsets(answer(&store, &a, &poll(10))), expected_a);
        assert_eq!(offsets(answer(&store, &b, &poll(10))), expected_b);
        assert_eq!(offsets(answer(&store, &a, &poll(2))), expected_a[..2]);
        assert_eq!(shard(b"key"), shard(b"key"));
        assert!((0..1000u32).all(|n| shard(&n.to_le_bytes()) < SHARD_COUNT));
        let pair = declaration(&[("pair", &["a", "b"], &[])]);
        let second = Placement { component: "pair".into(), host: "b".into() };
        assert_eq!(dealt(&pair, &second), (1..SHARD_COUNT).step_by(2).collect::<Vec<_>>());
    }

    // A commit of the first uncommitted event of a shard advances it; any other changes nothing.
    #[test]
    fn commits_advance_their_shard_in_order() {
        let (_directory, store) = declared();
        let (writer, worker) = (component("writer", "a"), component("worker", "a"));
        let key = &keys_of("a", 1)[0];
        let first = put(&store, &writer, NOTES, key, "1");
        let second = put(&store, &writer, NOTES, key, "2");

        assert_eq!(answer(&store, &worker, &commit(second, Ok(()))), Response::Committed);
        assert_eq!(offsets(answer(&store, &worker, &poll(10))), [first, second]);
        assert_eq!(answer(&store, &worker, &commit(first, Ok(()))), Response::Committed);
        assert_eq!(offsets(answer(&store, &worker, &poll(10))), [second]);
        answer(&store, &worker, &commit(second, Ok(())));
        assert_eq!(
            store.handle(&worker, &poll(10), NOW).expect("answered"),
            Outcome::Wait { topics: vec![NOTES.into(), Declaration::TOPIC.into()], until: None }
        );
        assert_eq!(
            refused(&store, &worker, &commit(99, Ok(()))),
            "`test:notes@1` holds no event at offset 99"
        );
        refused(&store, &writer, &commit(first, Ok(())));
    }

    // A retried event is held for a backoff that doubles, then taken again.
    #[test]
    fn retries_hold_the_event_with_backoff() {
        let (_directory, store) = declared();
        let (writer, worker) = (component("writer", "a"), component("worker", "a"));
        let offset = put(&store, &writer, NOTES, &keys_of("a", 1)[0], "1");
        let retry = commit(offset, Err(locket::Error::Retry("busy".into())));

        answer_at(&store, &worker, &retry, NOW);
        let held = Outcome::Wait {
            topics: vec![NOTES.into(), Declaration::TOPIC.into()],
            until: Some(NOW + BACKOFF),
        };
        assert_eq!(store.handle(&worker, &poll(10), NOW).expect("answered"), held);
        let later = NOW + BACKOFF;
        assert_eq!(offsets(answer_at(&store, &worker, &poll(10), later)), [offset]);
        answer_at(&store, &worker, &retry, later);
        let Outcome::Wait { until, .. } = store.handle(&worker, &poll(10), later).expect("answered")
        else {
            panic!("the event is held");
        };
        assert_eq!(until, Some(later + 2 * BACKOFF));

        assert_eq!(backoff(1), BACKOFF);
        assert_eq!(backoff(3), 4 * BACKOFF);
        assert_eq!(backoff(40), BACKOFF_CAP);
        assert_eq!(backoff(u32::MAX), BACKOFF_CAP);
    }

    // A rejected event is recorded as a dead letter, and the shard moves on.
    #[test]
    fn rejections_append_a_dead_letter() {
        let (_directory, store) = declared();
        let (writer, worker) = (component("writer", "a"), component("worker", "a"));
        let offset = put(&store, &writer, NOTES, &keys_of("a", 1)[0], "1");
        let reject = commit(offset, Err(locket::Error::Reject("malformed".into())));
        assert_eq!(
            store.handle(&worker, &reject, NOW).expect("answered"),
            Outcome::Done {
                response: Response::Committed,
                appended: Some(DeadLetter::TOPIC.into())
            }
        );
        let range =
            R::Range { topic: DeadLetter::TOPIC.into(), after: None, limit: 10, wait: false };
        let letters = records(answer(&store, &Principal::Operator, &range));
        let letter = letters[0].clone().decode::<DeadLetter>().expect("a dead letter");
        assert_eq!(letter.author, worker);
        assert_eq!(
            letter.value,
            Some(DeadLetter {
                group: "worker".into(),
                topic: NOTES.into(),
                offset,
                reason: "malformed".into()
            })
        );
        assert!(matches!(store.handle(&worker, &poll(10), NOW), Ok(Outcome::Wait { .. })));
    }

    // A blob is pinned while a newest event names it, and unpinned once none does.
    #[test]
    fn pins_follow_the_newest_events() {
        let (_directory, store) = store();
        let operator = Principal::Operator;
        let (one, two, three) = (Hash([1; 32]), Hash([2; 32]), Hash([3; 32]));
        let pending = |pin: &[Hash], unpin: &[Hash]| {
            let pins = store.pins().expect("the pins");
            assert_eq!((pins.pin.as_slice(), pins.unpin.as_slice()), (pin, unpin));
            store.settle(&pins).expect("the pins settle");
            assert!(store.pins().expect("the pins").is_empty());
        };

        answer(&store, &operator, &append(NOTES, "a", Some("1"), &[one, two, one]));
        pending(&[one, two], &[]);
        answer(&store, &operator, &append(NOTES, "b", Some("1"), &[two]));
        pending(&[], &[]);
        answer(&store, &operator, &append(NOTES, "a", Some("2"), &[three]));
        pending(&[three], &[one]);
        answer(&store, &operator, &append(NOTES, "b", None, &[]));
        pending(&[], &[two]);

        answer(&store, &operator, &append(NOTES, "c", Some("1"), &[one]));
        let stale = store.pins().expect("the pins");
        answer(&store, &operator, &append(NOTES, "c", None, &[]));
        store.settle(&stale).expect("the pins settle");
        pending(&[], &[one]);
    }
}
