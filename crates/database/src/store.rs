//! The store of a member, one fjall database: the events, the order they were stored in, the
//! newest event of each key, the events that name each body, and the bodies held.
//!
//! | keyspace | key | value |
//! |---|---|---|
//! | `meta` | a name | the store's format, and the position of its last event |
//! | `log` | offset | whether the event ends its batch, then its topic |
//! | `events` | topic, 0, offset | [`Stored`] |
//! | `newest` | topic, 0, 0 or 1 and the key | its newest offset, and whether that event has a value |
//! | `references` | hash, offset | the topic of the event at the offset, which names the body |
//! | `bodies` | hash | nothing: the body is held |
//! | `released` | hash | when the last event naming it was deleted, or it was held |
//!
//! The primary writes its events; a follower stores the events it receives at their offsets.
//! Each write is one batch, and writes are made one at a time.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use fjall::{Keyspace, KeyspaceCreateOptions, PersistMode, Readable as _};
use parking_lot::Mutex;
use schema::database::{Body, Conflict, Expected, Hash, Offset, Put, Record};
use schema::{Principal, Retention, TopicName};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::error::{Error, Result};

/// The format of the store this version reads and writes. A store of another format is refused.
pub(crate) const FORMAT: u32 = 1;

/// How long a body that no retained event names is kept: a day, in milliseconds.
pub(crate) const GRACE: u64 = 24 * 60 * 60 * 1000;

/// The number of events a read of the store returns, past which it ends at the next batch's end.
pub(crate) const PAGE: usize = 256;

/// The number of bytes of values a read of the store returns, past which it ends as [`PAGE`] does.
const PAGE_BYTES: usize = 4 << 20;

/// The names of the values of `meta`.
const FORMAT_KEY: &str = "format";
const POSITION: &str = "position";

/// What an append answers: the offset of its first event, or the conflict of the first put whose
/// condition does not hold.
pub(crate) type Appended = std::result::Result<Offset, Conflict>;

/// An event as the store keeps it, under its topic and offset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Stored {
    pub(crate) key: Option<String>,
    pub(crate) value: Option<Vec<u8>>,
    pub(crate) body: Option<Body>,
    pub(crate) author: Principal,
    pub(crate) time: u64,
}

impl Stored {
    /// Returns the event as a record of `topic` at `offset`.
    fn record(self, topic: &TopicName, offset: Offset) -> Record {
        Record {
            topic: topic.clone(),
            offset,
            key: self.key,
            value: self.value,
            body: self.body,
            author: self.author,
            time: self.time,
        }
    }
}

impl From<Record> for Stored {
    fn from(record: Record) -> Stored {
        Stored {
            key: record.key,
            value: record.value,
            body: record.body,
            author: record.author,
            time: record.time,
        }
    }
}

/// The offset of the last event, and its time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Position {
    offset: Offset,
    time: u64,
}

/// A key of a topic: the topic, and the key, or `None` for its events without one.
type Slot = (TopicName, Option<String>);

/// The newest event of a [`Slot`]: its offset, and whether it has a value.
type Newest = (Offset, bool);

/// What expiry does with a key whose newest event, one with a value, expires.
#[derive(Debug, Clone, Copy)]
enum Expiry<'a> {
    /// Appends a removal of the key by this author: the primary.
    Remove(&'a Principal),
    /// Unbinds the key, whose removal the primary appends: a follower.
    Unbind,
}

/// The store of a member.
pub(crate) struct Store {
    database: fjall::Database,
    meta: Keyspace,
    log: Keyspace,
    events: Keyspace,
    newest: Keyspace,
    references: Keyspace,
    bodies: Keyspace,
    released: Keyspace,
    /// Held while a write is computed and committed, so that writes are made one at a time.
    writing: Mutex<()>,
    /// The offset of the last event, published after each write.
    stored: watch::Sender<Offset>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("offset", &*self.stored.borrow())
            .finish_non_exhaustive()
    }
}

impl Store {
    /// Opens the store in `directory`, creating it in [`FORMAT`] if it holds nothing.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Corrupt`] for a store of another format or none, and the store's failure
    /// to open.
    pub(crate) fn open(directory: &Path) -> Result<Store> {
        let database = crate::blocking(|| fjall::Database::builder(directory).open())?;
        let keyspace = |name: &str| database.keyspace(name, KeyspaceCreateOptions::default);
        let store = Store {
            meta: keyspace("meta")?,
            log: keyspace("log")?,
            events: keyspace("events")?,
            newest: keyspace("newest")?,
            references: keyspace("references")?,
            bodies: keyspace("bodies")?,
            released: keyspace("released")?,
            database,
            writing: Mutex::new(()),
            stored: watch::Sender::new(Offset::ZERO),
        };
        match store.get::<u32>(&store.meta, FORMAT_KEY)? {
            Some(FORMAT) => {}
            None if store.meta.is_empty()? => {
                store.meta.insert(FORMAT_KEY, schema::encode(&FORMAT))?;
                store.database.persist(PersistMode::SyncData)?;
            }
            found => {
                let found = found.map_or_else(|| "no format".to_owned(), |n| format!("format {n}"));
                let message = format!("store of {found}, expected format {FORMAT}");
                return Err(Error::Corrupt(io::Error::new(
                    io::ErrorKind::InvalidData,
                    message,
                )));
            }
        }
        let offset = store.position()?.map_or(Offset::ZERO, |at| at.offset);
        store.stored.send_replace(offset);
        Ok(store)
    }

    /// Returns a receiver of the offset of the last event: [`Offset::ZERO`] while the store holds
    /// none.
    pub(crate) fn stored(&self) -> watch::Receiver<Offset> {
        self.stored.subscribe()
    }

    /// Returns the offset of the last event: [`Offset::ZERO`] while the store holds none.
    pub(crate) fn offset(&self) -> Offset {
        *self.stored.borrow()
    }

    /// Returns the postcard value of `key` in `keyspace`.
    fn get<T: DeserializeOwned>(
        &self,
        keyspace: &Keyspace,
        key: impl AsRef<[u8]>,
    ) -> Result<Option<T>> {
        let value = keyspace.get(key)?;
        value.map(|value| decode(&value)).transpose()
    }

    /// Returns the position of the last event, or `None` if the store holds none.
    fn position(&self) -> Result<Option<Position>> {
        self.get(&self.meta, POSITION)
    }

    /// Computes a write with `f` over the store as it is, and commits it, on disk once this
    /// returns.
    fn write<T>(&self, f: impl FnOnce(&mut Change<'_>) -> Result<T>) -> Result<T> {
        let _writing = self.writing.lock();
        let mut change = Change::new(self, self.position()?);
        let answer = f(&mut change)?;
        let offset = change.position.map_or(Offset::ZERO, |at| at.offset);
        let mut batch = self.database.batch();
        change.write(&mut batch);
        batch.commit()?;
        crate::blocking(|| self.database.persist(PersistMode::SyncData))?;
        self.stored.send_replace(offset);
        Ok(answer)
    }

    /// Appends `batch` by `author` at `time`, at the offsets after the last, if every put's
    /// condition holds and every body it names is held. In a topic `topics` compacts, each event
    /// deletes the older event of its key.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unavailable`] if a body was released before its event was appended, so
    /// the append may be made again, and the store's failure.
    pub(crate) fn append(
        &self,
        author: &Principal,
        time: u64,
        batch: &[Put<Body>],
        topics: &BTreeMap<TopicName, Retention>,
    ) -> Result<Appended> {
        self.write(|change| change.append(author, time, batch, topics))
    }

    /// Holds each body of `hashes` for a day from `time`, unless an event names it.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) fn hold(&self, time: u64, hashes: &[Hash]) -> Result<()> {
        self.write(|change| change.hold(time, hashes))
    }

    /// Deletes the events of each topic of `topics` that its period outlives at `time`, appends
    /// by `author` a removal of each key whose newest value that deletes, and forgets the bodies
    /// released a day before: the primary's retention.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) fn retain(
        &self,
        author: &Principal,
        time: u64,
        topics: &BTreeMap<TopicName, Retention>,
    ) -> Result<()> {
        self.write(|change| change.retain(time, topics, Expiry::Remove(author)))
    }

    /// Deletes the events of each topic of `topics` that its period outlives at `time`, unbinding
    /// each key whose newest value that deletes, and forgets the bodies released a day before: a
    /// follower's retention, which appends nothing.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) fn expire(&self, time: u64, topics: &BTreeMap<TopicName, Retention>) -> Result<()> {
        self.write(|change| change.retain(time, topics, Expiry::Unbind))
    }

    /// Stores `records`, which the primary holds after the last event and at or before `upto`,
    /// each at its offset; the last ends its batch. In a topic `topics` compacts, each event
    /// deletes the older event of its key, as the primary's did. Returns each body they name.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unavailable`] if the records are not in order after the last event and
    /// at or before `upto`, and the store's failure.
    pub(crate) fn receive(
        &self,
        records: Vec<Record>,
        upto: Offset,
        topics: &BTreeMap<TopicName, Retention>,
    ) -> Result<Vec<Hash>> {
        self.write(|change| change.receive(records, upto, topics))
    }

    /// Returns the offset of the newest event of `key` of `topic`, or of its events without a key
    /// if `key` is `None`, if that event has a value: the value a put expects.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) fn valued(&self, topic: &TopicName, key: Option<&str>) -> Result<Option<Offset>> {
        let newest = self.newest_of(topic, key)?;
        Ok(newest
            .filter(|(_, valued)| *valued)
            .map(|(offset, _)| offset))
    }

    /// Returns the offset of the newest event of `key` of `topic`, and whether it has a value.
    fn newest_of(&self, topic: &TopicName, key: Option<&str>) -> Result<Option<Newest>> {
        let value = self.newest.get(keyed(topic, key))?;
        value.map(|value| newest_value(&value)).transpose()
    }

    /// Returns whether the body `hash` is held.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) fn holds(&self, hash: &Hash) -> Result<bool> {
        Ok(self.bodies.contains_key(hash.0)?)
    }

    /// Returns the topics of the retained events that name the body `hash`.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) fn naming(&self, hash: &Hash) -> Result<BTreeSet<TopicName>> {
        let mut topics = BTreeSet::new();
        for guard in self.references.prefix(hash.0) {
            let (_, topic) = guard.into_inner()?;
            topics.insert(topic_of(&topic)?);
        }
        Ok(topics)
    }

    /// Returns each held body.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) fn held(&self) -> Result<Vec<Hash>> {
        let held = self.bodies.iter().map(|guard| hash_of(&guard.key()?));
        held.collect()
    }

    /// Returns a view of the store as it is now, which later writes do not change.
    pub(crate) fn view(&self) -> View {
        View {
            snapshot: self.database.snapshot(),
            meta: self.meta.clone(),
            log: self.log.clone(),
            events: self.events.clone(),
            newest: self.newest.clone(),
        }
    }
}

/// A view of the store as it was when it was taken.
pub(crate) struct View {
    snapshot: fjall::Snapshot,
    meta: Keyspace,
    log: Keyspace,
    events: Keyspace,
    newest: Keyspace,
}

impl View {
    /// Returns the offset of the last event the view holds: [`Offset::ZERO`] if it holds none.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) fn offset(&self) -> Result<Offset> {
        let position = self.snapshot.get(&self.meta, POSITION)?;
        let position = (position.map(|value| decode::<Position>(&value))).transpose()?;
        Ok(position.map_or(Offset::ZERO, |at| at.offset))
    }

    /// Returns the events of `topic`, or of its key `key` alone, after `after` and at or before
    /// `upto`, in order, scanning at most [`PAGE`] events and [`PAGE_BYTES`] of values; the offset
    /// the scan reached, which is `upto` once it has scanned them all; and whether it found any
    /// event of the topic.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) fn events(
        &self,
        topic: &TopicName,
        key: Option<&str>,
        after: Offset,
        upto: Offset,
    ) -> Result<(Vec<Record>, Offset, bool)> {
        let range = event_key(topic, after.next())..event_key(topic, upto.next());
        let mut records = Vec::new();
        let (mut bytes, mut found) = (0, false);
        for (scanned, guard) in self.snapshot.range(&self.events, range).enumerate() {
            let (stored_key, value) = guard.into_inner()?;
            let offset = offset_of(&stored_key)?;
            if scanned == PAGE || bytes > PAGE_BYTES {
                return Ok((records, Offset::from(u64::from(offset) - 1), true));
            }
            bytes += value.len();
            let stored: Stored = decode(&value)?;
            if key.is_none_or(|key| stored.key.as_deref() == Some(key)) {
                records.push(stored.record(topic, offset));
            }
            found = true;
        }
        Ok((records, upto, found))
    }

    /// Returns the event at `offset`, of any topic, or `None` where the store holds none there.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Corrupt`] for a logged event that is missing, and the store's failure.
    pub(crate) fn at(&self, offset: Offset) -> Result<Option<Record>> {
        let Some(value) = self.snapshot.get(&self.log, be(offset))? else {
            return Ok(None);
        };
        let Some((_, topic)) = value.split_first() else {
            return Err(corrupt("malformed log value"));
        };
        let topic = topic_of(topic)?;
        let stored = self.snapshot.get(&self.events, event_key(&topic, offset))?;
        let stored = stored.ok_or_else(|| corrupt("logged event missing"))?;
        Ok(Some(decode::<Stored>(&stored)?.record(&topic, offset)))
    }

    /// Returns the events of every topic after `after` and at or before `upto`, in order, and
    /// the offset they reach: `upto` once there are no more, and otherwise the end of a batch past
    /// [`PAGE`] events or [`PAGE_BYTES`] of values.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Corrupt`] for an offset whose event is missing, and the store's failure.
    pub(crate) fn log(&self, after: Offset, upto: Offset) -> Result<(Vec<Record>, Offset)> {
        let range = be(after.next())..be(upto.next());
        let mut records = Vec::new();
        let mut bytes = 0;
        for guard in self.snapshot.range(&self.log, range) {
            let (key, value) = guard.into_inner()?;
            let offset = offset_of(&key)?;
            let Some((&end, topic)) = value.split_first() else {
                return Err(corrupt("malformed log value"));
            };
            let topic = topic_of(topic)?;
            let stored = self.snapshot.get(&self.events, event_key(&topic, offset))?;
            let stored = stored.ok_or_else(|| corrupt("logged event missing"))?;
            bytes += stored.len();
            records.push(decode::<Stored>(&stored)?.record(&topic, offset));
            if end == 1 && (records.len() >= PAGE || bytes > PAGE_BYTES) {
                return Ok((records, offset));
            }
        }
        Ok((records, upto))
    }

    /// Returns the newest event of each key of `topic`, or of its key `key` alone, that has a
    /// value, in order.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) fn newest(&self, topic: &TopicName, key: Option<&str>) -> Result<Vec<Record>> {
        let mut offsets = Vec::new();
        let mut keep = |value: &[u8]| {
            let (offset, valued) = newest_value(value)?;
            if valued {
                offsets.push(offset);
            }
            Ok::<_, Error>(())
        };
        match key {
            Some(key) => {
                if let Some(value) = self.snapshot.get(&self.newest, keyed(topic, Some(key)))? {
                    keep(&value)?;
                }
            }
            None => {
                for guard in self.snapshot.prefix(&self.newest, topic_prefix(topic)) {
                    keep(&guard.into_inner()?.1)?;
                }
            }
        }
        offsets.sort();
        let mut records = Vec::with_capacity(offsets.len());
        for offset in offsets {
            if let Some(value) = self.snapshot.get(&self.events, event_key(topic, offset))? {
                records.push(decode::<Stored>(&value)?.record(topic, offset));
            }
        }
        Ok(records)
    }
}

/// The changes a write makes to the store, committed in one batch: what it reads sees the store
/// before the write, and what the write itself changed.
struct Change<'a> {
    store: &'a Store,
    position: Option<Position>,
    log: BTreeMap<Offset, Option<(TopicName, bool)>>,
    events: BTreeMap<(TopicName, Offset), Option<Stored>>,
    newest: BTreeMap<Slot, Option<Newest>>,
    references: BTreeMap<(Hash, Offset), Option<TopicName>>,
    bodies: BTreeMap<Hash, bool>,
    released: BTreeMap<Hash, Option<u64>>,
}

impl<'a> Change<'a> {
    fn new(store: &'a Store, position: Option<Position>) -> Change<'a> {
        Change {
            store,
            position,
            log: BTreeMap::new(),
            events: BTreeMap::new(),
            newest: BTreeMap::new(),
            references: BTreeMap::new(),
            bodies: BTreeMap::new(),
            released: BTreeMap::new(),
        }
    }

    /// Returns the offset of the last event: [`Offset::ZERO`] while the store holds none.
    fn offset(&self) -> Offset {
        self.position.map_or(Offset::ZERO, |at| at.offset)
    }

    /// Returns the time of the last event, or 0 while the store holds none.
    fn time(&self) -> u64 {
        self.position.map_or(0, |at| at.time)
    }

    /// Returns the offset of the newest event of `key` of `topic`, and whether it has a value.
    fn newest(&self, topic: &TopicName, key: Option<&str>) -> Result<Option<Newest>> {
        match self.newest.get(&(topic.clone(), key.map(str::to_owned))) {
            Some(changed) => Ok(*changed),
            None => self.store.newest_of(topic, key),
        }
    }

    /// Returns whether the body `hash` is held.
    fn holds(&self, hash: &Hash) -> Result<bool> {
        match self.bodies.get(hash) {
            Some(changed) => Ok(*changed),
            None => self.store.holds(hash),
        }
    }

    /// Returns whether a retained event names the body `hash`.
    fn is_named(&self, hash: &Hash) -> Result<bool> {
        let changed = self.references.range((*hash, Offset::ZERO)..);
        let changed = changed.take_while(|((named, _), _)| named == hash);
        if changed.clone().any(|(_, topic)| topic.is_some()) {
            return Ok(true);
        }
        let removed: BTreeSet<Offset> = changed.map(|((_, offset), _)| *offset).collect();
        for guard in self.store.references.prefix(hash.0) {
            let key = guard.key()?;
            if !removed.contains(&offset_of(&key)?) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Returns the event of `topic` at `offset`, if the store holds it.
    fn event(&self, topic: &TopicName, offset: Offset) -> Result<Option<Stored>> {
        match self.events.get(&(topic.clone(), offset)) {
            Some(changed) => Ok(changed.clone()),
            None => self.store.get(&self.store.events, event_key(topic, offset)),
        }
    }

    /// Stores the event `stored` of `topic` at `offset`, after the last event; `end` if it ends
    /// its batch. The body it names is held. In a topic `topics` compacts, it deletes the older
    /// event of its key.
    fn put(
        &mut self,
        topic: &TopicName,
        offset: Offset,
        stored: Stored,
        end: bool,
        topics: &BTreeMap<TopicName, Retention>,
    ) -> Result<()> {
        if topics.get(topic) == Some(&Retention::Compact)
            && let Some((older, _)) = self.newest(topic, stored.key.as_deref())?
            && let Some(event) = self.event(topic, older)?
        {
            self.delete(topic, older, &event, stored.time)?;
        }
        self.position = Some(Position {
            offset,
            time: self.time().max(stored.time),
        });
        let key = (topic.clone(), stored.key.clone());
        self.newest
            .insert(key, Some((offset, stored.value.is_some())));
        if let Some(body) = stored.body {
            self.references
                .insert((body.hash, offset), Some(topic.clone()));
            self.bodies.insert(body.hash, true);
            self.released.insert(body.hash, None);
        }
        self.log.insert(offset, Some((topic.clone(), end)));
        self.events.insert((topic.clone(), offset), Some(stored));
        Ok(())
    }

    /// Deletes the event `stored` of `topic` at `offset`, and releases its body at `time` if no
    /// other event names it.
    fn delete(
        &mut self,
        topic: &TopicName,
        offset: Offset,
        stored: &Stored,
        time: u64,
    ) -> Result<()> {
        self.events.insert((topic.clone(), offset), None);
        self.log.insert(offset, None);
        if let Some(body) = stored.body {
            self.references.insert((body.hash, offset), None);
            if !self.is_named(&body.hash)? {
                self.released.insert(body.hash, Some(time));
            }
        }
        Ok(())
    }

    /// Appends `batch` by `author` at `time` if every condition holds and every body is held.
    fn append(
        &mut self,
        author: &Principal,
        time: u64,
        batch: &[Put<Body>],
        topics: &BTreeMap<TopicName, Retention>,
    ) -> Result<Appended> {
        for (index, put) in batch.iter().enumerate() {
            let Some(expected) = put.expected else {
                continue;
            };
            let newest = self.store.valued(&put.topic, put.key.as_deref())?;
            if Expected::of(newest) != expected {
                let index = u32::try_from(index).expect("a batch has at most 256 puts");
                return Ok(Err(Conflict { index, newest }));
            }
        }
        for body in batch.iter().filter_map(|put| put.body.as_ref()) {
            if !self.holds(&body.hash)? {
                let hash = body.hash;
                let released = format!("body {hash} was released before its event was appended");
                return Err(Error::unavailable(released));
            }
        }
        let time = time.max(self.time());
        let first = self.offset().next();
        for (at, put) in batch.iter().enumerate() {
            let stored = Stored {
                key: put.key.clone(),
                value: put.value.clone(),
                body: put.body,
                author: author.clone(),
                time,
            };
            let offset = self.offset().next();
            self.put(&put.topic, offset, stored, at + 1 == batch.len(), topics)?;
        }
        Ok(Ok(first))
    }

    /// Holds each body of `hashes` for a day from `time`, unless an event names it.
    fn hold(&mut self, time: u64, hashes: &[Hash]) -> Result<()> {
        for hash in hashes {
            self.bodies.insert(*hash, true);
            if !self.is_named(hash)? {
                self.released.insert(*hash, Some(time));
            }
        }
        Ok(())
    }

    /// Stores `records` at their offsets, each after the last and at or before `upto`, which is
    /// then the last offset. Returns each body they name.
    fn receive(
        &mut self,
        records: Vec<Record>,
        upto: Offset,
        topics: &BTreeMap<TopicName, Retention>,
    ) -> Result<Vec<Hash>> {
        let count = records.len();
        let mut named = Vec::new();
        for (at, record) in records.into_iter().enumerate() {
            if record.offset <= self.offset() || record.offset > upto {
                let (offset, last) = (record.offset, self.offset());
                return Err(Error::unavailable(format!(
                    "received offset {offset} is not after {last} and at or before {upto}"
                )));
            }
            let (topic, offset) = (record.topic.clone(), record.offset);
            named.extend(record.body.map(|body| body.hash));
            self.put(
                &topic,
                offset,
                Stored::from(record),
                at + 1 == count,
                topics,
            )?;
        }
        if upto > self.offset() {
            self.position = Some(Position {
                offset: upto,
                time: self.time(),
            });
        }
        Ok(named)
    }

    /// Deletes the events of each topic of `topics` that its period outlives at `time`, does with
    /// each key whose newest value that deletes as `expiry` says, and forgets each body released
    /// a day before `time`.
    fn retain(
        &mut self,
        time: u64,
        topics: &BTreeMap<TopicName, Retention>,
        expiry: Expiry<'_>,
    ) -> Result<()> {
        let time = time.max(self.time());
        let mut removed = Vec::new();
        for (topic, retention) in topics {
            match retention {
                Retention::Forever | Retention::Compact => {}
                Retention::Period(seconds) => {
                    let cutoff = time.saturating_sub(seconds.saturating_mul(1000));
                    for guard in self.store.events.prefix(topic_prefix(topic)) {
                        let (key, value) = guard.into_inner()?;
                        let stored: Stored = decode(&value)?;
                        if stored.time >= cutoff {
                            break;
                        }
                        let offset = offset_of(&key)?;
                        self.delete(topic, offset, &stored, time)?;
                        let newest = self.newest(topic, stored.key.as_deref())?;
                        if newest.map(|(newest, _)| newest) == Some(offset) {
                            let slot = (topic.clone(), stored.key.clone());
                            if stored.value.is_some() && matches!(expiry, Expiry::Remove(_)) {
                                removed.push(slot);
                            } else {
                                self.newest.insert(slot, None);
                            }
                        }
                    }
                }
            }
        }
        if let Expiry::Remove(author) = expiry {
            let count = removed.len();
            for (at, (topic, key)) in removed.into_iter().enumerate() {
                let removal = Stored {
                    key,
                    value: None,
                    body: None,
                    author: author.clone(),
                    time,
                };
                let offset = self.offset().next();
                self.put(&topic, offset, removal, at + 1 == count, topics)?;
            }
        }
        self.forget(time)
    }

    /// Forgets each body released a day before `time`.
    fn forget(&mut self, time: u64) -> Result<()> {
        for guard in self.store.released.iter() {
            let (hash, released) = guard.into_inner()?;
            let hash = hash_of(&hash)?;
            if u64_of(&released)?.saturating_add(GRACE) < time && !self.released.contains_key(&hash)
            {
                self.released.insert(hash, None);
                self.bodies.insert(hash, false);
            }
        }
        Ok(())
    }

    /// Writes the changes into `batch`.
    fn write(self, batch: &mut fjall::OwnedWriteBatch) {
        let store = self.store;
        for (offset, logged) in self.log {
            match logged {
                Some((topic, end)) => {
                    let mut value = vec![u8::from(end)];
                    value.extend_from_slice(topic.as_str().as_bytes());
                    batch.insert(&store.log, be(offset), value);
                }
                None => batch.remove(&store.log, be(offset)),
            }
        }
        for ((topic, offset), stored) in self.events {
            let key = event_key(&topic, offset);
            match stored {
                Some(stored) => batch.insert(&store.events, key, schema::encode(&stored)),
                None => batch.remove(&store.events, key),
            }
        }
        for ((topic, key), newest) in self.newest {
            let key = keyed(&topic, key.as_deref());
            match newest {
                Some((offset, valued)) => {
                    let mut value = be(offset).to_vec();
                    value.push(u8::from(valued));
                    batch.insert(&store.newest, key, value);
                }
                None => batch.remove(&store.newest, key),
            }
        }
        for ((hash, offset), topic) in self.references {
            let key = [&hash.0[..], &be(offset)].concat();
            match topic {
                Some(topic) => batch.insert(&store.references, key, topic.as_str().as_bytes()),
                None => batch.remove(&store.references, key),
            }
        }
        for (hash, held) in self.bodies {
            if held {
                batch.insert(&store.bodies, hash.0, []);
            } else {
                batch.remove(&store.bodies, hash.0);
            }
        }
        for (hash, released) in self.released {
            match released {
                Some(time) => batch.insert(&store.released, hash.0, time.to_be_bytes()),
                None => batch.remove(&store.released, hash.0),
            }
        }
        if let Some(position) = self.position {
            batch.insert(&store.meta, POSITION, schema::encode(&position));
        }
    }
}

/// Returns the value postcard encodes in `bytes`, or [`Error::Corrupt`].
fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    schema::decode(bytes)
        .map_err(|error| Error::Corrupt(io::Error::new(io::ErrorKind::InvalidData, error)))
}

/// Returns [`Error::Corrupt`] for stored bytes that are not in the store's layout.
fn corrupt(message: &'static str) -> Error {
    Error::Corrupt(io::Error::new(io::ErrorKind::InvalidData, message))
}

/// Returns the eight big-endian bytes of `offset`: the key of `log`, and the end of the keys of
/// `events` and `references`.
fn be(offset: Offset) -> [u8; 8] {
    u64::from(offset).to_be_bytes()
}

/// Returns the prefix of the keys of `topic`'s events and newest events.
fn topic_prefix(topic: &TopicName) -> Vec<u8> {
    let mut prefix = topic.as_str().as_bytes().to_vec();
    prefix.push(0);
    prefix
}

/// Returns the key of the event of `topic` at `offset`.
fn event_key(topic: &TopicName, offset: Offset) -> Vec<u8> {
    let mut key = topic_prefix(topic);
    key.extend_from_slice(&be(offset));
    key
}

/// Returns the key of the newest event of `key` of `topic`: after the topic's prefix, 0 for the
/// events without a key, or 1 and the key.
fn keyed(topic: &TopicName, key: Option<&str>) -> Vec<u8> {
    let mut keyed = topic_prefix(topic);
    match key {
        None => keyed.push(0),
        Some(key) => {
            keyed.push(1);
            keyed.extend_from_slice(key.as_bytes());
        }
    }
    keyed
}

/// Returns the offset in the last eight big-endian bytes of `key`: the key of `log`, or of an
/// event or a reference to a body.
fn offset_of(key: &[u8]) -> Result<Offset> {
    let offset = key
        .last_chunk()
        .ok_or_else(|| corrupt("malformed stored key"))?;
    Ok(Offset::from(u64::from_be_bytes(*offset)))
}

/// Returns the number in the first eight big-endian bytes of `bytes`.
fn u64_of(bytes: &[u8]) -> Result<u64> {
    let number = bytes
        .first_chunk()
        .ok_or_else(|| corrupt("malformed stored number"))?;
    Ok(u64::from_be_bytes(*number))
}

/// Returns the hash whose 32 bytes are `bytes`.
fn hash_of(bytes: &[u8]) -> Result<Hash> {
    Hash::try_from(bytes).map_err(|_| corrupt("malformed stored hash"))
}

/// Returns the offset and whether it has a value, of a value of `newest`.
fn newest_value(value: &[u8]) -> Result<(Offset, bool)> {
    let Some((offset, &[valued])) = value.split_first_chunk() else {
        return Err(corrupt("malformed newest value"));
    };
    Ok((Offset::from(u64::from_be_bytes(*offset)), valued == 1))
}

/// Returns the topic named by `bytes`.
fn topic_of(bytes: &[u8]) -> Result<TopicName> {
    let text = std::str::from_utf8(bytes).map_err(|_| corrupt("malformed stored topic"))?;
    text.parse().map_err(|_| corrupt("malformed stored topic"))
}

#[cfg(test)]
mod model;

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;

    const NOTES: TopicName = TopicName::from_static("test.notes.v1");

    /// A store in a directory of its own.
    struct Opened {
        store: Store,
        directory: tempfile::TempDir,
    }

    impl Opened {
        fn new() -> Opened {
            let directory = tempfile::tempdir().expect("a directory");
            let store = Store::open(directory.path()).expect("the store opens");
            Opened { store, directory }
        }

        /// Appends `batch` at `time`, to topics that keep every event.
        fn append(&self, time: u64, batch: &[Put<Body>]) -> Appended {
            let author = Principal::Operator;
            let topics = BTreeMap::new();
            self.store
                .append(&author, time, batch, &topics)
                .expect("appended")
        }

        /// Applies the retention of `topics` at `time`.
        fn retain(&self, time: u64, topics: &BTreeMap<TopicName, Retention>) {
            let author = Principal::Operator;
            self.store.retain(&author, time, topics).expect("retained");
        }

        /// Returns every event of [`NOTES`] as its key, value and body.
        fn notes(&self) -> Vec<Note> {
            let view = self.store.view();
            let upto = view.offset().expect("an offset");
            let (records, ..) = view
                .events(&NOTES, None, Offset::ZERO, upto)
                .expect("events");
            records
                .into_iter()
                .map(|record| (record.key, record.value, record.body))
                .collect()
        }

        /// Returns every event of the store, in order.
        fn log(&self) -> Vec<Record> {
            let view = self.store.view();
            let upto = view.offset().expect("an offset");
            let (mut records, mut reached) = view.log(Offset::ZERO, upto).expect("a page");
            while reached < upto {
                let (page, next) = view.log(reached, upto).expect("a page");
                records.extend(page);
                reached = next;
            }
            records
        }
    }

    /// An event of [`NOTES`] as its key, value and body.
    type Note = (Option<String>, Option<Vec<u8>>, Option<Body>);

    fn note(key: &str, value: Option<u8>) -> Put<Body> {
        Put {
            topic: NOTES,
            key: Some(key.to_owned()),
            value: value.map(|value| vec![value]),
            body: None,
            expected: None,
        }
    }

    fn body() -> Body {
        Body {
            hash: Hash::of(b"body"),
            size: 4,
        }
    }

    #[test]
    fn a_put_expects_its_keys_newest_value_offset_or_zero() {
        let opened = Opened::new();
        let first = opened.append(0, &[note("a", Some(1))]);
        assert_eq!(first, Ok(Offset::from(1)));
        let stale = opened.append(
            0,
            &[
                note("b", Some(1)),
                note("a", Some(2)).expected(Expected::Absent),
            ],
        );
        let conflict = Conflict {
            index: 1,
            newest: Some(Offset::from(1)),
        };
        assert_eq!(stale, Err(conflict));
        assert_eq!(
            opened.append(
                0,
                &[note("a", None).expected(Expected::Newest(Offset::from(1)))]
            ),
            Ok(Offset::from(2))
        );
        let created = opened.append(0, &[note("a", Some(3)).expected(Expected::Absent)]);
        assert_eq!(created, Ok(Offset::from(3)));
        assert_eq!(opened.notes().len(), 3);
    }

    #[test]
    fn a_period_deletes_what_it_outlives_and_removes_a_newest_value() {
        let opened = Opened::new();
        let topics = BTreeMap::from([(NOTES, Retention::Period(60))]);
        opened
            .append(0, &[note("old", Some(1)), note("both", Some(1))])
            .expect("appended");
        opened
            .append(50_000, &[note("both", Some(2))])
            .expect("appended");
        opened.retain(70_000, &topics);
        let kept = vec![
            (Some("both".to_owned()), Some(vec![2]), None),
            (Some("old".to_owned()), None, None),
        ];
        assert_eq!(opened.notes(), kept);
        opened.retain(200_000, &topics);
        assert_eq!(opened.notes(), vec![(Some("both".to_owned()), None, None)]);
        assert_eq!(
            opened.store.valued(&NOTES, Some("old")).expect("an offset"),
            None
        );
    }

    #[test]
    fn a_followers_expiry_unbinds_a_newest_value_and_appends_nothing() {
        let opened = Opened::new();
        let topics = BTreeMap::from([(NOTES, Retention::Period(60))]);
        opened.append(0, &[note("old", Some(1))]).expect("appended");
        opened.store.expire(70_000, &topics).expect("expired");
        assert_eq!(opened.notes(), Vec::new());
        assert_eq!(opened.store.offset(), Offset::from(1));
        assert_eq!(
            opened.store.valued(&NOTES, Some("old")).expect("an offset"),
            None
        );
    }

    #[test]
    fn a_compacted_topic_drops_a_keys_older_event_as_the_newer_is_written() {
        let opened = Opened::new();
        let topics = BTreeMap::from([(NOTES, Retention::Compact)]);
        let author = Principal::Operator;
        let batch = [note("a", Some(1)), note("b", Some(1))];
        let appended = opened.store.append(&author, 0, &batch, &topics);
        appended.expect("appended").expect("no conflict");
        let batch = [note("a", Some(2)), note("b", None)];
        let appended = opened.store.append(&author, 0, &batch, &topics);
        appended.expect("appended").expect("no conflict");
        let kept = vec![
            (Some("a".to_owned()), Some(vec![2]), None),
            (Some("b".to_owned()), None, None),
        ];
        assert_eq!(opened.notes(), kept);
    }

    #[test]
    fn a_body_lives_while_named_and_a_day_after() {
        let opened = Opened::new();
        let body = body();
        let named = Put {
            body: Some(body),
            ..note("a", Some(1))
        };
        assert_matches!(
            opened.store.append(
                &Principal::Operator,
                0,
                std::slice::from_ref(&named),
                &BTreeMap::new()
            ),
            Err(Error::Unavailable(_)),
            "an unheld body is released"
        );
        opened.store.hold(0, &[body.hash]).expect("held");
        assert_matches!(opened.append(0, &[named]), Ok(_));
        let topics = BTreeMap::from([(NOTES, Retention::Period(1))]);
        opened.retain(10_000, &topics);
        assert_eq!(
            opened.store.naming(&body.hash).expect("naming"),
            BTreeSet::new()
        );
        assert!(opened.store.holds(&body.hash).expect("held"));
        opened.retain(10_000 + GRACE + 1, &topics);
        assert!(!opened.store.holds(&body.hash).expect("held"));
    }

    #[test]
    fn a_follower_stores_what_it_receives_at_the_primarys_offsets() {
        let primary = Opened::new();
        primary.store.hold(0, &[body().hash]).expect("held");
        let named = Put {
            body: Some(body()),
            ..note("a", Some(1))
        };
        primary
            .append(5, &[named, note("b", Some(2))])
            .expect("appended");
        primary.append(6, &[note("b", None)]).expect("appended");
        let follower = Opened::new();
        let topics = BTreeMap::new();
        let named = follower
            .store
            .receive(primary.log(), primary.store.offset(), &topics)
            .expect("received");
        assert_eq!(named, [body().hash]);
        assert_eq!(follower.log(), primary.log());
        assert_eq!(follower.store.offset(), Offset::from(3));
        assert!(follower.store.holds(&body().hash).expect("held"));
        assert_eq!(
            follower.store.naming(&body().hash).expect("naming"),
            BTreeSet::from([NOTES])
        );
        assert_eq!(
            follower.store.valued(&NOTES, Some("a")).expect("an offset"),
            Some(Offset::from(1))
        );
        let again = follower
            .store
            .receive(primary.log(), Offset::from(3), &topics);
        assert_matches!(
            again,
            Err(Error::Unavailable(_)),
            "an offset received twice"
        );
    }

    #[test]
    fn a_page_of_the_log_ends_at_the_end_of_a_batch() {
        let opened = Opened::new();
        let batch: Vec<Put<Body>> = (0..200).map(|_| note("a", Some(1))).collect();
        for _ in 0..3 {
            opened.append(0, &batch).expect("appended");
        }
        let view = opened.store.view();
        let (page, reached) = view.log(Offset::ZERO, Offset::from(600)).expect("a page");
        assert_eq!((page.len(), reached), (400, Offset::from(400)));
    }

    #[test]
    fn a_store_of_another_format_is_refused() {
        let opened = Opened::new();
        opened
            .store
            .meta
            .insert(FORMAT_KEY, schema::encode(&(FORMAT + 1)))
            .expect("written");
        let Opened { store, directory } = opened;
        drop(store);
        assert_matches!(Store::open(directory.path()), Err(Error::Corrupt(_)));
    }
}
