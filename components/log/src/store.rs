//! The store: `log`'s events and consumers' positions in redb.
//!
//! Each operation is answered in one transaction. Five tables:
//!
//! | Table | Key | Value | Holds |
//! |---|---|---|---|
//! | `events` | offset | an [`Entry`], postcard | Every event, in the one sequence |
//! | `topics` | (topic, offset) | | Each topic's offsets |
//! | `keys` | (topic, key) | offset | Each key's newest event, a removal included |
//! | `blobs` | hash | count | The number of keys whose newest event names each blob |
//! | `consumers` | (consumer, topic) | a [`Position`], postcard | Each consumer's position and lease |
//!
//! The next offset is one past the last of `events`. A consumer's position is the offset its
//! events of the topic are committed below; one host at a time holds its lease.

use std::collections::BTreeSet;
use std::ops::Bound;
use std::path::Path;

use locket::blob::{Blob, Hash};
use locket::log::{
    Append, Commit, Conflict, DeadLetter, Expected, Get, List, Named, Poll, Range, Record,
};
use locket::{Event as _, Placement, Principal, decode, encode};
use redb::{
    Database, Durability, ReadableDatabase as _, ReadableTable, Table, TableDefinition,
    WriteTransaction,
};
use serde::{Deserialize, Serialize};

/// Every event, by offset.
const EVENTS: TableDefinition<'_, u64, &[u8]> = TableDefinition::new("events");
/// Each topic's offsets.
const TOPICS: TableDefinition<'_, (&str, u64), ()> = TableDefinition::new("topics");
/// The offset of each key's newest event.
const KEYS: TableDefinition<'_, (&str, &[u8]), u64> = TableDefinition::new("keys");
/// The number of keys whose newest event names each blob.
const BLOBS: TableDefinition<'_, &[u8; 32], u64> = TableDefinition::new("blobs");
/// Each consumer's position in each topic it consumes.
const CONSUMERS: TableDefinition<'_, (&str, &str), &[u8]> = TableDefinition::new("consumers");

/// How long a poll holds a consumer's lease, in nanoseconds of the log's time.
pub(crate) const LEASE: u64 = 60_000_000_000;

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
    redb::CommitError,
    redb::SetDurabilityError
);

impl From<Error> for locket::Error {
    fn from(error: Error) -> locket::Error {
        match error {
            Error::Request(error) => error,
            Error::Store(error) => locket::Error::Retry(format!("store failed: {error}")),
        }
    }
}

/// What the store answers an operation that may wait with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome<T> {
    /// The response.
    Done(T),
    /// Nothing yet: the operation is answered again after an append to one of `topics`, or at
    /// `until`.
    Wait {
        /// The topics whose next append may answer it.
        topics: Vec<String>,
        /// The time, in nanoseconds of the log's time, at which it may be answered.
        until: Option<u64>,
    },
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

/// A consumer's position in a topic, and its lease.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Position {
    /// The offset the consumer's events of the topic are committed below.
    next: u64,
    /// The retries of the first uncommitted event.
    attempts: u32,
    /// The time before which that event is held.
    due: u64,
    /// The host whose replica holds the lease.
    holder: String,
    /// The time the lease ends.
    expires: u64,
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

    /// Appends `append` to `topic` from `principal` at the time `now` returns, once `hold` has
    /// made this host hold each blob it names, fetched from the author's host. Returns the
    /// event's offset, or the [`Conflict`] where its key's newest event is not as expected.
    ///
    /// # Errors
    ///
    /// Returns the error of `hold`, where the event is not appended; [`Error::Request`] where an
    /// event that names blobs is not a component's; and [`Error::Store`] where the database
    /// fails.
    pub(crate) async fn append(
        &self,
        principal: &Principal,
        topic: &str,
        append: &Append,
        hold: impl AsyncFn(Hash, &str) -> locket::Result<()>,
        now: impl Fn() -> u64,
    ) -> Result<Result<u64, Conflict>, Error> {
        if !append.blobs.is_empty() {
            let author = placement(principal)?;
            for blob in &append.blobs {
                hold(blob.hash, &author.host).await?;
            }
        }
        let entry = Entry {
            topic: topic.to_owned(),
            time: now(),
            author: principal.clone(),
            key: append.key.clone(),
            value: append.value.clone(),
            blobs: append.blobs.clone(),
        };
        let transaction = self.0.begin_write()?;
        let appended = {
            let mut tables = Tables::open(&transaction)?;
            let newest = tables
                .keys
                .get((topic, entry.key.as_slice()))?
                .map(|offset| offset.value());
            let holds = match (append.expected, newest) {
                (Expected::Any, _) | (Expected::Absent, None) => true,
                (Expected::Absent, Some(offset)) => {
                    stored(&tables.events, offset)?.value.is_none()
                }
                (Expected::At(at), newest) => newest == Some(at),
            };
            if holds { Ok(tables.write(&entry)?) } else { Err(Conflict(newest)) }
        };
        transaction.commit()?;
        Ok(appended)
    }

    /// Returns the newest event of a key of `topic`: its removal where it was removed, and
    /// `None` where it was never written.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`] where the database fails.
    pub(crate) fn get(&self, topic: &str, get: &Get) -> Result<Option<Record>, Error> {
        let transaction = self.0.begin_read()?;
        let (events, keys) = (transaction.open_table(EVENTS)?, transaction.open_table(KEYS)?);
        let Some(offset) = keys.get((topic, get.key.as_slice()))?.map(|offset| offset.value())
        else {
            return Ok(None);
        };
        Ok(Some(stored(&events, offset)?.record(offset)))
    }

    /// Returns the newest event of each key of `topic` after `after` that holds one, in the
    /// order of the keys' encodings, at most `limit`: a key whose newest event removes it is
    /// skipped.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`] where the database fails.
    pub(crate) fn list(&self, topic: &str, list: &List) -> Result<Vec<Record>, Error> {
        let transaction = self.0.begin_read()?;
        let (events, keys) = (transaction.open_table(EVENTS)?, transaction.open_table(KEYS)?);
        let start = list.after.as_deref().map_or(Bound::Included((topic, &[][..])), |after| {
            Bound::Excluded((topic, after))
        });
        let mut records = Vec::new();
        for item in keys.range((start, Bound::Unbounded))? {
            if records.len() == list.limit as usize {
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

    /// Returns the events of `topic` after `after`, at most `limit`; where there are none and
    /// `wait` is set, waits for the topic's next append.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`] where the database fails.
    pub(crate) fn range(&self, topic: &str, range: &Range) -> Result<Outcome<Vec<Record>>, Error> {
        let transaction = self.0.begin_read()?;
        let (events, topics) = (transaction.open_table(EVENTS)?, transaction.open_table(TOPICS)?);
        let records = history(&events, &topics, topic, range.after, range.limit)?;
        Ok(if records.is_empty() && range.wait && range.limit > 0 {
            Outcome::Wait { topics: vec![topic.to_owned()], until: None }
        } else {
            Outcome::Done(records)
        })
    }

    /// Returns the events of `topic` after the position of `principal`'s consumer, at most
    /// `limit`, for a poll that began at `began`, answered at `now`.
    ///
    /// Where no other host holds the consumer's lease, the poll takes or renews it for its host
    /// until `now` and [`LEASE`]. It waits while another host holds the lease, while the first
    /// uncommitted event is held for a retry, and while there are none; a wait ends at half a
    /// lease after `began`, answered with no events.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Request`] where `principal` is not a component, and [`Error::Store`]
    /// where the database fails.
    pub(crate) fn poll(
        &self,
        principal: &Principal,
        topic: &str,
        poll: &Poll,
        began: u64,
        now: u64,
    ) -> Result<Outcome<Vec<Record>>, Error> {
        let Placement { component, host } = placement(principal)?;
        let deadline = began.saturating_add(LEASE / 2);
        let mut transaction = self.0.begin_write()?;
        transaction.set_durability(Durability::None)?;
        let outcome = {
            let mut tables = Tables::open(&transaction)?;
            let mut position = position(&tables.consumers, component, topic)?;
            if position.holder != *host && position.expires > now {
                let held = Outcome::Wait { topics: Vec::new(), until: Some(position.expires) };
                return Ok(bounded(held, now, deadline));
            }
            position.holder.clone_from(host);
            position.expires = now.saturating_add(LEASE);
            tables.consumers.insert((component.as_str(), topic), encode(&position).as_slice())?;
            if position.due > now {
                Outcome::Wait { topics: Vec::new(), until: Some(position.due) }
            } else {
                let after = position.next.checked_sub(1);
                let (events, topics) = (&tables.events, &tables.topics);
                let records = history(events, topics, topic, after, poll.limit)?;
                if records.is_empty() && poll.limit > 0 {
                    Outcome::Wait { topics: vec![topic.to_owned()], until: None }
                } else {
                    Outcome::Done(records)
                }
            }
        };
        transaction.commit()?;
        Ok(bounded(outcome, now, deadline))
    }

    /// Commits the event at `offset` of `topic` for `principal`'s consumer with `result`, where
    /// it is the first uncommitted event; a commit of any other event changes nothing.
    ///
    /// Handled, the position moves past the event. Retried, the event is held for a backoff
    /// that doubles with each retry. Rejected, a [`DeadLetter`] is appended and the position
    /// moves past the event.
    ///
    /// A commit is taken only from the host that holds the consumer's lease.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Request`] where `principal` is not a component, `topic` holds no event at
    /// the offset, or another host holds the lease; and [`Error::Store`] where the database
    /// fails.
    pub(crate) fn commit(
        &self,
        principal: &Principal,
        topic: &str,
        commit: &Commit,
        now: u64,
    ) -> Result<(), Error> {
        let Placement { component, host } = placement(principal)?;
        let consumer = component.as_str();
        let offset = commit.offset;
        let transaction = self.0.begin_write()?;
        {
            let mut tables = Tables::open(&transaction)?;
            if tables.topics.get((topic, offset))?.is_none() {
                let reason = format!("`{topic}` holds no event at offset {offset}");
                return Err(locket::Error::Reject(reason).into());
            }
            let position = position(&tables.consumers, consumer, topic)?;
            if position.holder != *host {
                let reason = "the consumer's lease is held by another host".to_owned();
                return Err(locket::Error::Reject(reason).into());
            }
            let first = tables
                .topics
                .range((topic, position.next)..=(topic, u64::MAX))?
                .next()
                .transpose()?
                .map(|(key, _)| key.value().1);
            if first != Some(offset) {
                return Ok(());
            }
            let position = match &commit.result {
                Ok(()) => Position { next: offset + 1, attempts: 0, due: 0, ..position },
                Err(locket::Error::Retry(_)) => {
                    let attempts = position.attempts.saturating_add(1);
                    let due = now.saturating_add(backoff(attempts));
                    Position { attempts, due, ..position }
                }
                Err(locket::Error::Reject(reason)) => {
                    let letter = DeadLetter {
                        consumer: consumer.to_owned(),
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
                    Position { next: offset + 1, attempts: 0, due: 0, ..position }
                }
            };
            tables.consumers.insert((consumer, topic), encode(&position).as_slice())?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Returns, for each hash of `named`, whether the newest event of any key names its blob.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`] where the database fails.
    pub(crate) fn named(&self, named: &Named) -> Result<Vec<bool>, Error> {
        let transaction = self.0.begin_read()?;
        let blobs = transaction.open_table(BLOBS)?;
        named.0.iter().map(|hash| Ok(blobs.get(&hash.0)?.is_some())).collect()
    }
}

/// The tables, open in a write transaction.
struct Tables<'t> {
    events: Table<'t, u64, &'static [u8]>,
    topics: Table<'t, (&'static str, u64), ()>,
    keys: Table<'t, (&'static str, &'static [u8]), u64>,
    blobs: Table<'t, &'static [u8; 32], u64>,
    consumers: Table<'t, (&'static str, &'static str), &'static [u8]>,
}

impl<'t> Tables<'t> {
    /// Opens each table in `transaction`, creating it where absent.
    fn open(transaction: &'t WriteTransaction) -> Result<Tables<'t>, Error> {
        Ok(Tables {
            events: transaction.open_table(EVENTS)?,
            topics: transaction.open_table(TOPICS)?,
            keys: transaction.open_table(KEYS)?,
            blobs: transaction.open_table(BLOBS)?,
            consumers: transaction.open_table(CONSUMERS)?,
        })
    }

    /// Stores `entry` at the next offset as its key's newest event, counts the blobs it names
    /// and uncounts those its key's previous newest named, and returns its offset.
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
        }
        for hash in named.difference(&names) {
            let count = self.blobs.get(&hash.0)?.map_or(0, |count| count.value());
            if count > 1 {
                self.blobs.insert(&hash.0, count - 1)?;
            } else {
                self.blobs.remove(&hash.0)?;
            }
        }
        self.events.insert(offset, encode(entry).as_slice())?;
        self.topics.insert((topic, offset), ())?;
        Ok(offset)
    }
}

/// Returns `outcome`, a poll's, bounded by `deadline`: a wait ends there, answered with no
/// events.
fn bounded(outcome: Outcome<Vec<Record>>, now: u64, deadline: u64) -> Outcome<Vec<Record>> {
    match outcome {
        Outcome::Wait { .. } if now >= deadline => Outcome::Done(Vec::new()),
        Outcome::Wait { topics, until } => {
            let until = until.map_or(deadline, |until| until.min(deadline));
            Outcome::Wait { topics, until: Some(until) }
        }
        done @ Outcome::Done(_) => done,
    }
}

/// Returns the placement of the component `principal` is.
fn placement(principal: &Principal) -> Result<&Placement, Error> {
    let Principal::Component(placement) = principal else {
        return Err(locket::Error::Reject(format!("`{principal}` is no component")).into());
    };
    Ok(placement)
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

/// Returns the events of `topic` after the offset `after`, at most `limit`.
fn history(
    events: &impl ReadableTable<u64, &'static [u8]>,
    topics: &impl ReadableTable<(&'static str, u64), ()>,
    topic: &str,
    after: Option<u64>,
    limit: u32,
) -> Result<Vec<Record>, Error> {
    let start = after.map_or(Bound::Included((topic, 0)), |after| Bound::Excluded((topic, after)));
    let end = Bound::Included((topic, u64::MAX));
    let mut records = Vec::new();
    for item in topics.range((start, end))?.take(limit as usize) {
        let offset = item?.0.value().1;
        records.push(stored(events, offset)?.record(offset));
    }
    Ok(records)
}

/// Returns `consumer`'s position in `topic`.
fn position(
    consumers: &impl ReadableTable<(&'static str, &'static str), &'static [u8]>,
    consumer: &str,
    topic: &str,
) -> Result<Position, Error> {
    let stored = consumers.get((consumer, topic))?;
    Ok(stored.map(|position| decode(position.value())).transpose()?.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use futures::executor::block_on;
    use locket::log::{Consumer, Producer, Reader};

    use super::*;

    /// The topic the tests write.
    const NOTES: &str = "test:notes@1";

    /// The time every operation is at, unless a test names another.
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

    /// Returns the append of `value` as `key`'s, naming the blobs of `hashes`.
    fn append(key: &str, value: Option<&str>, hashes: &[Hash], expected: Expected) -> Append {
        let blobs = hashes
            .iter()
            .map(|hash| Blob { hash: *hash, size: 1, media_type: "text/plain".into() })
            .collect();
        Append { key: encode(key), value: value.map(encode), blobs, expected }
    }

    /// Appends `append` to `topic` as `writer` on `a`, every blob held at once.
    fn appended(store: &Store, topic: &str, append: &Append) -> Result<u64, Conflict> {
        let writer = component("writer", "a");
        block_on(store.append(&writer, topic, append, async |_, _| Ok(()), || NOW))
            .expect("the append is answered")
    }

    /// Appends `value` as `key`'s on `topic`, and returns its offset.
    fn put(store: &Store, topic: &str, key: &str, value: &str) -> u64 {
        appended(store, topic, &append(key, Some(value), &[], Expected::Any))
            .expect("an unconditional append happens")
    }

    /// Returns the offsets of `records`.
    fn offsets(records: &[Record]) -> Vec<u64> {
        records.iter().map(|record| record.offset).collect()
    }

    /// Returns the offsets of the records an outcome holds.
    fn done(outcome: Outcome<Vec<Record>>) -> Vec<u64> {
        match outcome {
            Outcome::Done(records) => offsets(&records),
            outcome @ Outcome::Wait { .. } => panic!("the operation waits: {outcome:?}"),
        }
    }

    /// Returns the wait for an append to `topics` or the time `until`.
    fn wait(topics: &[&str], until: Option<u64>) -> Outcome<Vec<Record>> {
        Outcome::Wait { topics: topics.iter().map(|topic| (*topic).to_owned()).collect(), until }
    }

    /// Returns what `worker` on `host` takes of [`NOTES`] in a poll that began at `began`,
    /// answered at `now`.
    fn poll_at(store: &Store, host: &str, began: u64, now: u64) -> Outcome<Vec<Record>> {
        let worker = component("worker", host);
        let poll = Poll { limit: 10 };
        store.poll(&worker, NOTES, &poll, began, now).expect("the poll is answered")
    }

    /// Returns what `worker` on `host` takes of [`NOTES`] in a poll that begins at `now`.
    fn poll(store: &Store, host: &str, now: u64) -> Outcome<Vec<Record>> {
        poll_at(store, host, now, now)
    }

    /// Commits `offset` of [`NOTES`] for `worker` on `host` with `result` at `now`.
    fn commit_from(
        store: &Store,
        host: &str,
        offset: u64,
        result: locket::Result<()>,
        now: u64,
    ) -> Result<(), Error> {
        let worker = component("worker", host);
        store.commit(&worker, NOTES, &Commit { offset, result }, now)
    }

    /// Commits `offset` of [`NOTES`] for `worker` on `a` with `result` at `now`.
    fn commit(store: &Store, offset: u64, result: locket::Result<()>, now: u64) {
        commit_from(store, "a", offset, result, now).expect("the commit is stored");
    }

    // Offsets are one sequence across topics; each event is stamped with its author and time.
    #[test]
    fn appends_take_one_sequence_across_topics() {
        let (_directory, store) = store();
        assert_eq!(put(&store, NOTES, "one", "1"), 0);
        assert_eq!(put(&store, "test:other@1", "one", "1"), 1);
        assert_eq!(put(&store, NOTES, "two", "2"), 2);

        let range = |after, limit| Range { after, limit, wait: false };
        let Outcome::Done(notes) = store.range(NOTES, &range(None, 10)).expect("answered") else {
            panic!("the range waits");
        };
        assert_eq!(offsets(&notes), [0, 2]);
        assert_eq!(notes[1].author, component("writer", "a"));
        assert_eq!(notes[1].time, NOW);
        assert_eq!(notes[1].key, encode("two"));
        assert_eq!(notes[1].value, Some(encode("2")));
        assert_eq!(done(store.range(NOTES, &range(Some(0), 10)).expect("answered")), [2]);
        assert_eq!(done(store.range(NOTES, &range(None, 1)).expect("answered")), [0]);
    }

    // The events outlive the store that wrote them, and the sequence continues after them.
    #[test]
    fn events_outlive_the_store() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("log.redb");
        let store = Store::open(&path).expect("the store opens");
        put(&store, NOTES, "one", "1");
        drop(store);

        let store = Store::open(&path).expect("the store opens again");
        let record = store.get(NOTES, &Get { key: encode("one") }).expect("answered");
        assert_eq!(record.and_then(|record| record.value), Some(encode("1")));
        assert_eq!(put(&store, NOTES, "two", "2"), 1);
    }

    // `Get` returns a key's newest event, a removal included; `List` the newest event of each key
    // that holds one, in key order, a removed key neither returned nor counted.
    #[test]
    fn keys_hold_their_newest_event() {
        let (_directory, store) = store();
        put(&store, NOTES, "b", "1");
        put(&store, NOTES, "a", "2");
        put(&store, NOTES, "b", "3");
        put(&store, "test:other@1", "c", "4");
        appended(&store, NOTES, &append("a", None, &[], Expected::Any)).expect("appended");
        put(&store, NOTES, "c", "5");

        let get = |key: &str| {
            let record = store.get(NOTES, &Get { key: encode(key) }).expect("answered");
            record.map(|record| (record.offset, record.value))
        };
        assert_eq!(get("b"), Some((2, Some(encode("3")))));
        assert_eq!(get("a"), Some((4, None)));
        assert_eq!(get("z"), None);

        let list = |after: Option<&str>, limit| {
            let list = List { after: after.map(encode), limit };
            offsets(&store.list(NOTES, &list).expect("answered"))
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
        let absent = append("k", Some("1"), &[], Expected::Absent);
        assert_eq!(appended(&store, NOTES, &absent), Ok(0));
        assert_eq!(appended(&store, NOTES, &absent), Err(Conflict(Some(0))));
        let at = |offset| append("k", Some("2"), &[], Expected::At(offset));
        assert_eq!(appended(&store, NOTES, &at(5)), Err(Conflict(Some(0))));
        assert_eq!(appended(&store, NOTES, &at(0)), Ok(1));
        let new = append("new", Some("1"), &[], Expected::At(0));
        assert_eq!(appended(&store, NOTES, &new), Err(Conflict(None)));

        let removal = append("k", None, &[], Expected::At(1));
        assert_eq!(appended(&store, NOTES, &removal), Ok(2));
        assert_eq!(appended(&store, NOTES, &absent), Ok(3));
    }

    // A range with nothing after `after` waits for the topic where asked to, and only then.
    #[test]
    fn ranges_wait_for_the_next_append() {
        let (_directory, store) = store();
        put(&store, NOTES, "k", "1");
        let range = |wait, limit| Range { after: Some(0), limit, wait };
        assert_eq!(store.range(NOTES, &range(true, 10)).expect("answered"), wait(&[NOTES], None));
        let none = Vec::<u64>::new();
        assert_eq!(done(store.range(NOTES, &range(false, 10)).expect("answered")), none);
        assert_eq!(done(store.range(NOTES, &range(true, 0)).expect("answered")), none);
        put(&store, NOTES, "k", "2");
        assert_eq!(done(store.range(NOTES, &range(true, 10)).expect("answered")), [1]);
    }

    // A request decodes only as the wire type of the interface it was sent on.
    #[test]
    fn requests_decode_only_on_their_interface() {
        let append = encode(&Producer::Append(append("k", Some("1"), &[], Expected::Any)));
        assert!(decode::<Producer>(&append).is_ok());
        assert!(decode::<Reader>(&append).is_err());
        assert!(decode::<Consumer>(&append).is_err());
        let get = encode(&Reader::Get(Get { key: encode("k") }));
        assert!(decode::<Producer>(&get).is_err());
        assert!(decode::<Consumer>(&get).is_err());
    }

    // An append is stored only once each blob it names is held, fetched from the author's host.
    #[test]
    fn appends_wait_for_their_blobs_to_be_held() {
        let (_directory, store) = store();
        let (one, two) = (Hash([1; 32]), Hash([2; 32]));
        let named = append("k", Some("1"), &[one, two], Expected::Any);
        let writer = component("writer", "a");

        let unreachable = async |_, _: &str| Err(locket::Error::Retry("unreachable".into()));
        let unheld = block_on(store.append(&writer, NOTES, &named, unreachable, || NOW));
        assert!(matches!(unheld, Err(Error::Request(locket::Error::Retry(_)))));
        assert_eq!(store.get(NOTES, &Get { key: encode("k") }).expect("answered"), None);
        assert_eq!(store.named(&Named(vec![one, two])).expect("answered"), [false, false]);

        let held = RefCell::new(Vec::new());
        let hold = async |hash, host: &str| {
            held.borrow_mut().push((hash, host.to_owned()));
            Ok(())
        };
        let offset = block_on(store.append(&writer, NOTES, &named, hold, || NOW));
        assert_eq!(offset.expect("answered"), Ok(0));
        assert_eq!(held.into_inner(), [(one, "a".to_owned()), (two, "a".to_owned())]);
    }

    // A hash is named while the newest event of a key names its blob.
    #[test]
    fn named_follows_the_newest_events() {
        let (_directory, store) = store();
        let (one, two, three) = (Hash([1; 32]), Hash([2; 32]), Hash([3; 32]));
        let named = || store.named(&Named(vec![one, two, three])).expect("answered");
        let write = |key, value, hashes: &[Hash]| {
            appended(&store, NOTES, &append(key, value, hashes, Expected::Any)).expect("appended")
        };

        write("a", Some("1"), &[one, two, one]);
        assert_eq!(named(), [true, true, false]);
        write("b", Some("1"), &[two]);
        write("a", Some("2"), &[three]);
        assert_eq!(named(), [false, true, true]);
        write("b", None, &[]);
        assert_eq!(named(), [false, false, true]);
        assert_eq!(store.named(&Named(Vec::new())).expect("answered"), Vec::<bool>::new());
    }

    /// Half a lease: the longest a poll waits.
    const HALF: u64 = LEASE / 2;

    /// Returns whether `outcome` waits for the lease: on no topic.
    fn waits_for_the_lease(outcome: &Outcome<Vec<Record>>) -> bool {
        matches!(outcome, Outcome::Wait { topics, .. } if topics.is_empty())
    }

    // One replica takes a consumer's events at a time: another host's poll waits for the lease
    // for at most half a lease.
    #[test]
    fn a_second_replica_waits_for_the_lease() {
        let (_directory, store) = store();
        let offset = put(&store, NOTES, "k", "1");
        assert_eq!(done(poll(&store, "a", NOW)), [offset]);
        assert_eq!(poll(&store, "b", NOW), wait(&[], Some(NOW + HALF)));

        let renewed = NOW + 10;
        assert_eq!(done(poll(&store, "a", renewed)), [offset]);
        assert_eq!(poll(&store, "b", NOW + LEASE - 5), wait(&[], Some(renewed + LEASE)));
    }

    // A standby's poll answers with no events at half a lease, and leaves the lease where it is.
    #[test]
    fn a_standby_poll_answers_empty_at_half_a_lease() {
        let (_directory, store) = store();
        let offset = put(&store, NOTES, "k", "1");
        assert_eq!(done(poll(&store, "a", NOW)), [offset]);
        assert_eq!(poll_at(&store, "b", NOW, NOW + HALF - 1), wait(&[], Some(NOW + HALF)));
        assert_eq!(done(poll_at(&store, "b", NOW, NOW + HALF)), Vec::<u64>::new());
        assert_eq!(done(poll(&store, "a", NOW + HALF)), [offset]);
    }

    // A holder that polls in a loop keeps its lease through ten leases with no events.
    #[test]
    fn a_holder_idle_for_ten_leases_keeps_its_lease() {
        let (_directory, store) = store();
        for half in 0..20 {
            let began = NOW + half * HALF;
            assert_eq!(poll_at(&store, "a", began, began), wait(&[NOTES], Some(began + HALF)));
            assert_eq!(done(poll_at(&store, "a", began, began + HALF)), Vec::<u64>::new());
            assert!(waits_for_the_lease(&poll(&store, "b", began + HALF)));
        }
        let offset = put(&store, NOTES, "k", "1");
        let later = NOW + 20 * HALF;
        assert_eq!(done(poll(&store, "a", later)), [offset]);
        assert_eq!(done(poll_at(&store, "b", later, later + HALF)), Vec::<u64>::new());
    }

    // A lease that lapses passes to the next host that polls, at the same position.
    #[test]
    fn a_lapsed_lease_passes_to_the_next_poll() {
        let (_directory, store) = store();
        let first = put(&store, NOTES, "k", "1");
        let second = put(&store, NOTES, "k", "2");
        assert_eq!(done(poll(&store, "a", NOW)), [first, second]);
        commit(&store, first, Ok(()), NOW);

        let lapsed = NOW + LEASE;
        assert_eq!(done(poll(&store, "b", lapsed)), [second]);
        assert_eq!(poll(&store, "a", lapsed), wait(&[], Some(lapsed + HALF)));
    }

    // A commit is taken only from the host that holds the lease; from another it changes nothing.
    #[test]
    fn a_commit_without_the_lease_is_rejected() {
        let (_directory, store) = store();
        let offset = put(&store, NOTES, "k", "1");
        let refused = |host| match commit_from(&store, host, offset, Ok(()), NOW) {
            Err(Error::Request(locket::Error::Reject(reason))) => reason,
            other => panic!("the commit is taken: {other:?}"),
        };
        assert_eq!(refused("a"), "the consumer's lease is held by another host");
        assert_eq!(done(poll(&store, "a", NOW)), [offset]);
        assert_eq!(refused("b"), "the consumer's lease is held by another host");
        assert_eq!(done(poll(&store, "a", NOW)), [offset]);
        commit(&store, offset, Ok(()), NOW);
        assert_eq!(poll(&store, "a", NOW), wait(&[NOTES], Some(NOW + HALF)));
    }

    // A commit of the first uncommitted event advances the position; any other changes nothing.
    #[test]
    fn commits_advance_in_order() {
        let (_directory, store) = store();
        let first = put(&store, NOTES, "k", "1");
        put(&store, "test:other@1", "k", "1");
        let second = put(&store, NOTES, "j", "1");

        assert_eq!(done(poll(&store, "a", NOW)), [first, second]);
        commit(&store, second, Ok(()), NOW);
        assert_eq!(done(poll(&store, "a", NOW)), [first, second]);
        commit(&store, first, Ok(()), NOW);
        assert_eq!(done(poll(&store, "a", NOW)), [second]);
        commit(&store, second, Ok(()), NOW);
        assert_eq!(poll(&store, "a", NOW), wait(&[NOTES], Some(NOW + HALF)));

        let worker = component("worker", "a");
        let unknown = Commit { offset: 1, result: Ok(()) };
        assert!(matches!(
            store.commit(&worker, NOTES, &unknown, NOW),
            Err(Error::Request(locket::Error::Reject(reason)))
                if reason == "`test:notes@1` holds no event at offset 1"
        ));
    }

    // A retried event is held for a backoff that doubles, then taken again.
    #[test]
    fn retries_hold_the_event_with_backoff() {
        let (_directory, store) = store();
        let offset = put(&store, NOTES, "k", "1");
        let retry = || Err(locket::Error::Retry("busy".into()));

        assert_eq!(done(poll(&store, "a", NOW)), [offset]);
        commit(&store, offset, retry(), NOW);
        assert_eq!(poll(&store, "a", NOW), wait(&[], Some(NOW + BACKOFF)));
        let later = NOW + BACKOFF;
        assert_eq!(done(poll(&store, "a", later)), [offset]);
        commit(&store, offset, retry(), later);
        assert_eq!(poll(&store, "a", later), wait(&[], Some(later + 2 * BACKOFF)));
        commit(&store, offset, Ok(()), later);
        assert_eq!(poll(&store, "a", later), wait(&[NOTES], Some(later + HALF)));

        assert_eq!(backoff(1), BACKOFF);
        assert_eq!(backoff(3), 4 * BACKOFF);
        assert_eq!(backoff(40), BACKOFF_CAP);
        assert_eq!(backoff(u32::MAX), BACKOFF_CAP);
    }

    // A rejected event is recorded as a dead letter, and the position moves past it.
    #[test]
    fn rejections_append_a_dead_letter() {
        let (_directory, store) = store();
        let offset = put(&store, NOTES, "k", "1");
        assert_eq!(done(poll(&store, "a", NOW)), [offset]);
        commit(&store, offset, Err(locket::Error::Reject("malformed".into())), NOW);

        let range = Range { after: None, limit: 10, wait: false };
        let Outcome::Done(letters) = store.range(DeadLetter::TOPIC, &range).expect("answered")
        else {
            panic!("the range waits");
        };
        let letter = letters[0].clone().decode::<DeadLetter>().expect("a dead letter");
        assert_eq!(letter.author, component("worker", "a"));
        assert_eq!(
            letter.value,
            Some(DeadLetter {
                consumer: "worker".into(),
                topic: NOTES.into(),
                offset,
                reason: "malformed".into(),
            })
        );
        assert_eq!(poll(&store, "a", NOW), wait(&[NOTES], Some(NOW + HALF)));
    }
}
