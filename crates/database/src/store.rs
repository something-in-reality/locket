//! The store of a member, one fjall database: the events, the order they were stored in, the
//! newest event of each key, the events that name each body, and the bodies it keeps.
//!
//! | keyspace | key | value |
//! |---|---|---|
//! | `meta` | a name | the store's format, and the position of its last event |
//! | `log` | offset | its topic, and whether the event ends its batch |
//! | `events` | topic, 0, offset | [`Stored`] |
//! | `newest` | topic, 0, 0 or 1 and the key | its newest offset, and whether that event has a value |
//! | `references` | hash, offset | the topic of the event at the offset, which names the body |
//! | `bodies` | hash | nothing: the store keeps the body |
//! | `released` | hash | when the last event naming it was deleted, or it was kept |
//! | `epochs` | offset | the [`Epoch`] that begins at the offset |
//!
//! Each value is the postcard of its type, and each offset in a key is its eight big-endian bytes,
//! so that keys sort by offset.
//!
//! `epochs` is the store's history: the first offset written under each epoch. Nothing deletes
//! it, so the epoch of every offset up to the last is known after retention deletes its event.
//!
//! The primary writes its events; a follower stores the events it receives at their offsets.
//! Each write is one batch, and writes are committed one at a time.
//!
//! Beside fjall's files, the file [`WRITTEN`] holds the offset of the last event a committed write
//! stored, as eight big-endian bytes, written once the write is on disk. fjall opens a journal
//! that a damaged byte cuts short as the part before it, so a store that opens with its last
//! event before that offset has lost events, and is refused.

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::FileExt as _;
use std::panic::AssertUnwindSafe;
use std::path::Path;

use fjall::{Keyspace, KeyspaceCreateOptions, PersistMode, Readable as _};
use parking_lot::Mutex;
use schema::database::{Body, Conflict, Expected, Hash, Offset, Put, Record};
use schema::{Principal, Retention, TopicName};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::error::{Error, Result, Unanswered, Unreadable};

/// The format of the store this version reads and writes. A store of another format is refused.
pub(crate) const FORMAT: u32 = 3;

/// How long a body that no retained event names is kept: a day, in milliseconds.
pub(crate) const GRACE: u64 = 24 * 60 * 60 * 1000;

/// The number of events a read of the store returns, past which it ends at the next batch's end.
pub(crate) const PAGE: usize = 256;

/// The number of bytes of values a read of the store returns, past which it ends as [`PAGE`] does.
const PAGE_BYTES: usize = 4 << 20;

/// The names of the values of `meta`.
const FORMAT_KEY: &str = "format";
const POSITION: &str = "position";

/// The file in the store's directory that holds the offset of the last event a committed write
/// stored.
const WRITTEN: &str = "written";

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
pub(crate) struct Position {
    offset: Offset,
    time: u64,
}

/// An *epoch*: the serial of the declaration under which a member began as the primary. Each
/// event is appended under the epoch of the primary that appends it, and two primaries never
/// share an epoch, since a declaration names one primary. So two stores that hold the same offset
/// under the same epoch hold the same events up to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub(crate) struct Epoch(pub(crate) u64);

impl std::fmt::Display for Epoch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// A key of a topic: the topic, and the key, or `None` for its events without one.
type Slot = (TopicName, Option<String>);

/// The newest event of a [`Slot`]: its offset, and whether it has a value.
pub(crate) type Newest = (Offset, bool);

/// An event as the log names it: its topic, and whether it ends its batch.
pub(crate) type Logged = (TopicName, bool);

/// What expiry does with a key whose newest event, one with a value, expires.
#[derive(Debug, Clone, Copy)]
enum Expiry<'a> {
    /// Appends a removal of the key by this author, under this epoch: the primary.
    Remove(&'a Principal, Epoch),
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
    epochs: Keyspace,
    /// Locked while a write is computed and committed, so that writes are committed one at a time.
    writing: Mutex<()>,
    /// The offset of the last event, published after each write.
    stored: watch::Sender<Offset>,
    /// [`WRITTEN`], rewritten after each write.
    written: std::fs::File,
    /// Whether a test makes each write fail, as fjall does once it is poisoned.
    #[cfg(test)]
    pub(crate) poisoned: std::sync::atomic::AtomicBool,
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
    /// Returns [`Error::Store`] for a store of another format or none, for damaged files, also
    /// where fjall panics on them, and for a store whose last event is before the last one a
    /// write stored, and the store's failure to open.
    pub(crate) fn open(directory: &Path) -> Result<Store> {
        let opened = std::panic::catch_unwind(AssertUnwindSafe(|| Store::opened(directory)));
        opened.unwrap_or_else(|panic| {
            let said = (panic.downcast_ref::<String>().map(String::as_str))
                .or_else(|| panic.downcast_ref::<&str>().copied())
                .unwrap_or("no message");
            Err(Unreadable::Panicked(said.to_owned()).into())
        })
    }

    /// Opens the store in `directory` as [`Store::open`] does, which catches fjall's panics.
    fn opened(directory: &Path) -> Result<Store> {
        let database = crate::blocking(|| fjall::Database::builder(directory).open())?;
        let written = crate::blocking(|| {
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(directory.join(WRITTEN))
        })?;
        let keyspace = |name: &str| database.keyspace(name, KeyspaceCreateOptions::default);
        let store = Store {
            meta: keyspace("meta")?,
            log: keyspace("log")?,
            events: keyspace("events")?,
            newest: keyspace("newest")?,
            references: keyspace("references")?,
            bodies: keyspace("bodies")?,
            released: keyspace("released")?,
            epochs: keyspace("epochs")?,
            database,
            writing: Mutex::new(()),
            stored: watch::Sender::new(Offset::ZERO),
            written,
            #[cfg(test)]
            poisoned: std::sync::atomic::AtomicBool::new(false),
        };
        match store.get::<u32>(&store.meta, FORMAT_KEY)? {
            Some(FORMAT) => {}
            None if store.meta.is_empty()? => {
                store.meta.insert(FORMAT_KEY, schema::encode(&FORMAT))?;
                store.database.persist(PersistMode::SyncData)?;
            }
            Some(found) => return Err(Unreadable::Format { found }.into()),
            None => return Err(Unreadable::Unformatted.into()),
        }
        let offset = store.position()?.map_or(Offset::ZERO, |at| at.offset);
        let written = store.written()?;
        if offset < written {
            let lost = Unreadable::Lost {
                held: offset,
                written,
            };
            return Err(lost.into());
        }
        store.stored.send_replace(offset);
        Ok(store)
    }

    /// Returns the offset that [`WRITTEN`] holds: [`Offset::ZERO`] while it is empty.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`] if it holds anything but eight bytes, and the file's failure.
    fn written(&self) -> Result<Offset> {
        let mut bytes = Vec::new();
        crate::blocking(|| std::io::Read::read_to_end(&mut &self.written, &mut bytes))?;
        match <[u8; 8]>::try_from(bytes.as_slice()) {
            Ok(offset) => Ok(Offset::from(u64::from_be_bytes(offset))),
            Err(_) if bytes.is_empty() => Ok(Offset::ZERO),
            Err(_) => Err(Unreadable::Written.into()),
        }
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

    /// Computes a write with `f` over the store as it is, and commits it: on disk before any
    /// reader sees it, so no reader, a follower among them, sees an event a crash then loses.
    fn write<T>(&self, f: impl FnOnce(&mut Change<'_>) -> Result<T>) -> Result<T> {
        let _writing = self.writing.lock();
        #[cfg(test)]
        if self.poisoned.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(fjall::Error::Poisoned.into());
        }
        let mut change = Change::new(self, self.position()?);
        let answer = f(&mut change)?;
        let offset = change.position.map_or(Offset::ZERO, |at| at.offset);
        let mut batch = self
            .database
            .batch()
            .durability(Some(PersistMode::SyncData));
        change.write(&mut batch);
        crate::blocking(|| batch.commit())?;
        if let Err(error) = crate::blocking(|| self.written.write_all_at(&be(offset), 0)) {
            tracing::warn!("failed to write the store's last offset: {error}");
        }
        self.stored.send_replace(offset);
        Ok(answer)
    }

    /// Appends `batch` to `topic` by `author` under `epoch` at `time`, at the offsets after the last, if
    /// every put's condition holds and the store keeps every body it names. In a topic `topics`
    /// compacts, each event deletes the older event of its key.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unavailable`] if a body was released before its event was appended, so
    /// the append may be sent again, or if the store's last epoch is after `epoch`; and the
    /// store's failure.
    pub(crate) fn append(
        &self,
        epoch: Epoch,
        author: &Principal,
        time: u64,
        topic: &TopicName,
        batch: &[Put<Body>],
        topics: &BTreeMap<TopicName, Retention>,
    ) -> Result<Appended> {
        self.write(|change| change.append(epoch, author, time, topic, batch, topics))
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
    /// by `author` under `epoch` a removal of each key whose newest value that deletes, and
    /// forgets the bodies released a day before: the primary's retention.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unavailable`] if it appends a removal and the store's last epoch is after
    /// `epoch`, and the store's failure.
    pub(crate) fn retain(
        &self,
        author: &Principal,
        epoch: Epoch,
        time: u64,
        topics: &BTreeMap<TopicName, Retention>,
    ) -> Result<()> {
        let released = self.released(time)?;
        let expiry = Expiry::Remove(author, epoch);
        self.write(|change| change.retain(time, topics, expiry, &released))
    }

    /// Deletes the events of each topic of `topics` that its period outlives at `time`, unbinding
    /// each key whose newest value that deletes, and forgets the bodies released a day before: a
    /// follower's retention, which appends nothing.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) fn expire(&self, time: u64, topics: &BTreeMap<TopicName, Retention>) -> Result<()> {
        let released = self.released(time)?;
        self.write(|change| change.retain(time, topics, Expiry::Unbind, &released))
    }

    /// Returns each body released a day before `time`, read without the lock that writes take,
    /// so that the scan delays no write; a write forgets those still released ([`Change::forget`]).
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    fn released(&self, time: u64) -> Result<Vec<Hash>> {
        let mut released = Vec::new();
        for guard in self.released.iter() {
            let (hash, since) = guard.into_inner()?;
            if decode::<u64>(&since)?.saturating_add(GRACE) < time {
                released.push(hash_of(&hash)?);
            }
        }
        Ok(released)
    }

    /// Stores `records`, which the primary holds after the last event and at or before `upto`,
    /// each at its offset, and `epochs`, each epoch of the primary that begins after the last
    /// event and at or before `upto`, at its first offset; the last record ends its batch. In a
    /// topic `topics` compacts, each event deletes the older event of its key, as the primary's
    /// did. Returns each body they name.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unavailable`] if the records or the epochs are not in order after the last
    /// event and at or before `upto`, or an epoch is not after the last, and the store's failure.
    pub(crate) fn receive(
        &self,
        records: Vec<Record>,
        epochs: &[(Offset, Epoch)],
        upto: Offset,
        topics: &BTreeMap<TopicName, Retention>,
    ) -> Result<Vec<Hash>> {
        self.write(|change| change.receive(records, epochs, upto, topics))
    }

    /// Returns the epoch of the last event, or `None` while the store holds none.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    fn epoch(&self) -> Result<Option<Epoch>> {
        let Some(guard) = self.epochs.iter().next_back() else {
            return Ok(None);
        };
        let (_, epoch) = guard.into_inner()?;
        Ok(Some(decode(&epoch)?))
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
        self.get(&self.newest, keyed(topic, key))
    }

    /// Returns whether the store keeps the body `hash`.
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
            topics.insert(decode(&topic)?);
        }
        Ok(topics)
    }

    /// Returns each body the store keeps.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) fn bodies(&self) -> Result<Vec<Hash>> {
        let kept = self.bodies.iter().map(|guard| hash_of(&guard.key()?));
        kept.collect()
    }

    /// Returns a view of the store as it is now, which later writes do not change.
    pub(crate) fn view(&self) -> View {
        View {
            snapshot: self.database.snapshot(),
            meta: self.meta.clone(),
            log: self.log.clone(),
            events: self.events.clone(),
            newest: self.newest.clone(),
            epochs: self.epochs.clone(),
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
    epochs: Keyspace,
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

    /// Returns the epoch of `offset`: the last that begins at or before it, or `None` for
    /// [`Offset::ZERO`], before every event.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) fn epoch(&self, offset: Offset) -> Result<Option<Epoch>> {
        if offset == Offset::ZERO {
            return Ok(None);
        }
        let mut before = self.snapshot.range(&self.epochs, ..=be(offset));
        let Some(guard) = before.next_back() else {
            return Ok(None);
        };
        let (_, epoch) = guard.into_inner()?;
        Ok(Some(decode(&epoch)?))
    }

    /// Returns each epoch that begins after `after` and at or before `upto`, at its first offset,
    /// in order.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) fn epochs(&self, after: Offset, upto: Offset) -> Result<Vec<(Offset, Epoch)>> {
        let range = be(after.next())..be(upto.next());
        let mut epochs = Vec::new();
        for guard in self.snapshot.range(&self.epochs, range) {
            let (first, epoch) = guard.into_inner()?;
            epochs.push((offset_of(&first)?, decode(&epoch)?));
        }
        Ok(epochs)
    }

    /// Returns the events of every topic after `after` and at or before `upto`, in order, and
    /// the offset they reach: `upto` once there are no more, and otherwise the end of a batch past
    /// [`PAGE`] events or [`PAGE_BYTES`] of values.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`] for an offset whose event is missing, and the store's failure.
    pub(crate) fn log(&self, after: Offset, upto: Offset) -> Result<(Vec<Record>, Offset)> {
        let range = be(after.next())..be(upto.next());
        let mut records = Vec::new();
        let mut bytes = 0;
        for guard in self.snapshot.range(&self.log, range) {
            let (key, value) = guard.into_inner()?;
            let offset = offset_of(&key)?;
            let (topic, end): Logged = decode(&value)?;
            let stored = self.snapshot.get(&self.events, event_key(&topic, offset))?;
            let stored = stored.ok_or(Error::from(Unreadable::Missing(offset)))?;
            bytes += stored.len();
            records.push(decode::<Stored>(&stored)?.record(&topic, offset));
            if end && (records.len() >= PAGE || bytes > PAGE_BYTES) {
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
            let (offset, valued): Newest = decode(value)?;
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
    log: BTreeMap<Offset, Option<Logged>>,
    events: BTreeMap<(TopicName, Offset), Option<Stored>>,
    newest: BTreeMap<Slot, Option<Newest>>,
    references: BTreeMap<(Hash, Offset), Option<TopicName>>,
    bodies: BTreeMap<Hash, bool>,
    released: BTreeMap<Hash, Option<u64>>,
    epochs: BTreeMap<Offset, Epoch>,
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
            epochs: BTreeMap::new(),
        }
    }

    /// Returns the epoch of the last event, or `None` while the store holds none.
    fn epoch(&self) -> Result<Option<Epoch>> {
        match self.epochs.last_key_value() {
            Some((_, epoch)) => Ok(Some(*epoch)),
            None => self.store.epoch(),
        }
    }

    /// Records that the events after the last are written under `epoch`: it begins at the next
    /// offset unless it is the last event's epoch.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unavailable`] if the last event's epoch is after `epoch`, as it is on a
    /// member that a declaration older than the store's last epoch makes the primary.
    fn begin(&mut self, epoch: Epoch) -> Result<()> {
        match self.epoch()? {
            Some(last) if last == epoch => Ok(()),
            Some(last) if last > epoch => {
                Err(Error::unavailable(Unanswered::Superseded { epoch, last }))
            }
            _ => {
                self.epochs.insert(self.offset().next(), epoch);
                Ok(())
            }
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

    /// Returns whether the store keeps the body `hash`.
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
    /// its batch. The store keeps the body it names. In a topic `topics` compacts, it deletes the older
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

    /// Appends `batch` to `topic` by `author` under `epoch` at `time` if every condition holds and the store
    /// keeps every body.
    fn append(
        &mut self,
        epoch: Epoch,
        author: &Principal,
        time: u64,
        topic: &TopicName,
        batch: &[Put<Body>],
        topics: &BTreeMap<TopicName, Retention>,
    ) -> Result<Appended> {
        for (index, put) in batch.iter().enumerate() {
            let Some(expected) = put.expected else {
                continue;
            };
            let newest = self.store.valued(topic, put.key.as_deref())?;
            if Expected::of(newest) != expected {
                let index = u32::try_from(index).expect("a batch has at most 256 puts");
                return Ok(Err(Conflict { index, newest }));
            }
        }
        for body in batch.iter().filter_map(|put| put.body.as_ref()) {
            if !self.holds(&body.hash)? {
                return Err(Error::unavailable(Unanswered::Released(body.hash)));
            }
        }
        self.begin(epoch)?;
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
            self.put(topic, offset, stored, at + 1 == batch.len(), topics)?;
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
    /// then the last offset, and `epochs` at their first offsets, each in that range and after the
    /// last epoch. Returns each body they name.
    fn receive(
        &mut self,
        records: Vec<Record>,
        epochs: &[(Offset, Epoch)],
        upto: Offset,
        topics: &BTreeMap<TopicName, Retention>,
    ) -> Result<Vec<Hash>> {
        for &(first, epoch) in epochs {
            let last = self
                .epochs
                .last_key_value()
                .map_or(self.offset(), |(at, _)| *at);
            if first <= last || first > upto {
                return Err(Error::unavailable(Unanswered::Unordered {
                    offset: first,
                    last,
                    upto,
                }));
            }
            if let Some(last) = self.epoch()?
                && last >= epoch
            {
                return Err(Error::unavailable(Unanswered::Superseded { epoch, last }));
            }
            self.epochs.insert(first, epoch);
        }
        let count = records.len();
        let mut named = Vec::new();
        for (at, record) in records.into_iter().enumerate() {
            if record.offset <= self.offset() || record.offset > upto {
                return Err(Error::unavailable(Unanswered::Unordered {
                    offset: record.offset,
                    last: self.offset(),
                    upto,
                }));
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
    /// each key whose newest value that deletes as `expiry` says, and forgets each body of
    /// `released` still released a day before `time`.
    fn retain(
        &mut self,
        time: u64,
        topics: &BTreeMap<TopicName, Retention>,
        expiry: Expiry<'_>,
        released: &[Hash],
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
                            if stored.value.is_some() && matches!(expiry, Expiry::Remove(..)) {
                                removed.push(slot);
                            } else {
                                self.newest.insert(slot, None);
                            }
                        }
                    }
                }
            }
        }
        if let Expiry::Remove(author, epoch) = expiry
            && !removed.is_empty()
        {
            self.begin(epoch)?;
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
        self.forget(time, released)
    }

    /// Forgets each body of `released` that the store still records as released a day before
    /// `time`: one referenced again since it was read is kept.
    fn forget(&mut self, time: u64, released: &[Hash]) -> Result<()> {
        for hash in released {
            if self.released.contains_key(hash) {
                continue;
            }
            let since: Option<u64> = self.store.get(&self.store.released, hash.0)?;
            if since.is_some_and(|since| since.saturating_add(GRACE) < time) {
                self.released.insert(*hash, None);
                self.bodies.insert(*hash, false);
            }
        }
        Ok(())
    }

    /// Writes the changes into `batch`.
    fn write(self, batch: &mut fjall::OwnedWriteBatch) {
        let store = self.store;
        for (offset, logged) in self.log {
            match logged {
                Some(logged) => batch.insert(&store.log, be(offset), schema::encode(&logged)),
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
                Some(newest) => batch.insert(&store.newest, key, schema::encode(&newest)),
                None => batch.remove(&store.newest, key),
            }
        }
        for ((hash, offset), topic) in self.references {
            let key = [&hash.0[..], &be(offset)].concat();
            match topic {
                Some(topic) => batch.insert(&store.references, key, schema::encode(&topic)),
                None => batch.remove(&store.references, key),
            }
        }
        for (hash, kept) in self.bodies {
            if kept {
                batch.insert(&store.bodies, hash.0, schema::encode(&()));
            } else {
                batch.remove(&store.bodies, hash.0);
            }
        }
        for (hash, released) in self.released {
            match released {
                Some(time) => batch.insert(&store.released, hash.0, schema::encode(&time)),
                None => batch.remove(&store.released, hash.0),
            }
        }
        for (first, epoch) in self.epochs {
            batch.insert(&store.epochs, be(first), schema::encode(&epoch));
        }
        if let Some(position) = self.position {
            batch.insert(&store.meta, POSITION, schema::encode(&position));
        }
    }
}

/// Returns the value postcard encodes in `bytes`, or [`Error::Store`].
fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    schema::decode(bytes).map_err(|error| Error::from(Unreadable::Value(error)))
}

/// Returns the eight big-endian bytes of `offset`: the key of `log` and `epochs`, and the end of
/// the keys of `events` and `references`.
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
    let offset = key.last_chunk().ok_or(Error::from(Unreadable::Key))?;
    Ok(Offset::from(u64::from_be_bytes(*offset)))
}

/// Returns the hash whose 32 bytes are `bytes`.
fn hash_of(bytes: &[u8]) -> Result<Hash> {
    Hash::try_from(bytes).map_err(|_| Error::from(Unreadable::Key))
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

        /// Appends `batch` to [`NOTES`] at `time`, where topics keep every event.
        fn append(&self, time: u64, batch: &[Put<Body>]) -> Appended {
            let author = Principal::Operator;
            let topics = BTreeMap::new();
            self.store
                .append(Epoch(1), &author, time, &NOTES, batch, &topics)
                .expect("appended")
        }

        /// Applies the retention of `topics` at `time`.
        fn retain(&self, time: u64, topics: &BTreeMap<TopicName, Retention>) {
            let author = Principal::Operator;
            self.store
                .retain(&author, Epoch(1), time, topics)
                .expect("retained");
        }

        /// Returns each epoch of the store, at its first offset.
        fn epochs(&self) -> Vec<(Offset, Epoch)> {
            let view = self.store.view();
            let upto = view.offset().expect("an offset");
            view.epochs(Offset::ZERO, upto).expect("the epochs")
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
            logged(&self.store).expect("the log")
        }
    }

    /// Returns every event of `store`, in order.
    fn logged(store: &Store) -> Result<Vec<Record>> {
        let view = store.view();
        let upto = view.offset()?;
        let (mut records, mut reached) = view.log(Offset::ZERO, upto)?;
        while reached < upto {
            let (page, next) = view.log(reached, upto)?;
            records.extend(page);
            reached = next;
        }
        Ok(records)
    }

    /// An event of [`NOTES`] as its key, value and body.
    type Note = (Option<String>, Option<Vec<u8>>, Option<Body>);

    fn note(key: &str, value: Option<u8>) -> Put<Body> {
        Put {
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
    fn a_put_expects_its_keys_newest_value_offset_or_absent() {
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
        let appended = opened
            .store
            .append(Epoch(1), &author, 0, &NOTES, &batch, &topics);
        appended.expect("appended").expect("no conflict");
        let batch = [note("a", Some(2)), note("b", None)];
        let appended = opened
            .store
            .append(Epoch(1), &author, 0, &NOTES, &batch, &topics);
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
                Epoch(1),
                &Principal::Operator,
                0,
                &NOTES,
                std::slice::from_ref(&named),
                &BTreeMap::new()
            ),
            Err(Error::Unavailable(_)),
            "an unheld body is released"
        );
        opened.store.hold(0, &[body.hash]).expect("kept");
        assert_matches!(opened.append(0, &[named]), Ok(_));
        let topics = BTreeMap::from([(NOTES, Retention::Period(1))]);
        opened.retain(10_000, &topics);
        assert_eq!(
            opened.store.naming(&body.hash).expect("naming"),
            BTreeSet::new()
        );
        assert!(opened.store.holds(&body.hash).expect("kept"));
        opened.retain(10_000 + GRACE - 1, &topics);
        let held = opened.store.holds(&body.hash).expect("kept");
        assert!(held, "a body unnamed for less than a day is kept");
        opened.retain(10_000 + GRACE + 1, &topics);
        assert!(!opened.store.holds(&body.hash).expect("kept"));
    }

    #[test]
    fn a_follower_stores_what_it_receives_at_the_primarys_offsets() {
        let primary = Opened::new();
        primary.store.hold(0, &[body().hash]).expect("kept");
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
            .receive(
                primary.log(),
                &primary.epochs(),
                primary.store.offset(),
                &topics,
            )
            .expect("received");
        assert_eq!(named, [body().hash]);
        assert_eq!(follower.log(), primary.log());
        assert_eq!(follower.epochs(), [(Offset::from(1), Epoch(1))]);
        assert_eq!(follower.store.offset(), Offset::from(3));
        assert!(follower.store.holds(&body().hash).expect("kept"));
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
            .receive(primary.log(), &[], Offset::from(3), &topics);
        assert_matches!(
            again,
            Err(Error::Unavailable(_)),
            "an offset received twice"
        );
    }

    #[test]
    fn each_offset_keeps_its_epoch_after_compaction_deletes_its_event() {
        let opened = Opened::new();
        let topics = BTreeMap::from([(NOTES, Retention::Compact)]);
        let author = Principal::Operator;
        let append = |epoch, value| {
            let batch = [note("a", Some(value))];
            opened
                .store
                .append(Epoch(epoch), &author, 0, &NOTES, &batch, &topics)
        };
        for (epoch, value) in [(2, 1), (2, 2), (5, 3), (5, 4)] {
            append(epoch, value)
                .expect("appended")
                .expect("no conflict");
        }
        let view = opened.store.view();
        let epoch = |offset: u64| view.epoch(Offset::from(offset)).expect("an epoch");
        assert_eq!(opened.log().len(), 1, "compaction keeps the newest event");
        let epochs = [
            None,
            Some(Epoch(2)),
            Some(Epoch(2)),
            Some(Epoch(5)),
            Some(Epoch(5)),
        ];
        assert_eq!((0..=4).map(epoch).collect::<Vec<_>>(), epochs);
        let began = [(Offset::from(1), Epoch(2)), (Offset::from(3), Epoch(5))];
        assert_eq!(opened.epochs(), began);
        assert_matches!(
            append(4, 5),
            Err(Error::Unavailable(_)),
            "an epoch before the last"
        );
    }

    #[test]
    fn a_follower_stores_the_epochs_it_receives_only_in_order_after_its_last() {
        let follower = Opened::new();
        let topics = BTreeMap::new();
        let received = |epochs: &[(u64, u64)], upto: u64| {
            let epochs: Vec<_> = (epochs.iter())
                .map(|(first, epoch)| (Offset::from(*first), Epoch(*epoch)))
                .collect();
            let upto = Offset::from(upto);
            follower.store.receive(Vec::new(), &epochs, upto, &topics)
        };
        assert_matches!(received(&[(1, 2), (3, 5)], 4), Ok(_));
        assert_matches!(
            received(&[(4, 6)], 6),
            Err(Error::Unavailable(_)),
            "at or before the last"
        );
        assert_matches!(
            received(&[(7, 6)], 6),
            Err(Error::Unavailable(_)),
            "after upto"
        );
        assert_matches!(
            received(&[(5, 5)], 6),
            Err(Error::Unavailable(_)),
            "not after the last"
        );
        assert_matches!(received(&[(6, 7)], 6), Ok(_));
        let began =
            [(1, 2), (3, 5), (6, 7)].map(|(first, epoch)| (Offset::from(first), Epoch(epoch)));
        assert_eq!(follower.epochs(), began);
    }

    /// Each format with the BLAKE3 hash of the bytes the store writes for a key and a value of
    /// each keyspace, from format 3. A changed shape is a new format: `FORMAT` is raised and its
    /// entry added, and no entry changes.
    const SHAPES: [(u32, &str); 1] = [(3, "169844aca715a7c5")];

    #[test]
    fn the_format_belongs_to_the_stores_shape() {
        let offset = Offset::from(2);
        let stored = Stored {
            key: Some("a".to_owned()),
            value: Some(vec![1]),
            body: Some(body()),
            author: Principal::Operator,
            time: 1,
        };
        let logged: Logged = (NOTES, true);
        let newest: Newest = (offset, true);
        let written = [
            schema::encode(&FORMAT),
            schema::encode(&Position { offset, time: 1 }),
            be(offset).to_vec(),
            schema::encode(&logged),
            event_key(&NOTES, offset),
            schema::encode(&stored),
            keyed(&NOTES, Some("a")),
            schema::encode(&newest),
            [&body().hash.0[..], &be(offset)].concat(),
            schema::encode(&NOTES),
            schema::encode(&()),
            schema::encode(&1_u64),
            schema::encode(&Epoch(3)),
        ];
        let shape = blake3::hash(&written.concat()).to_hex();
        let shape = &shape.as_str()[..16];
        let formats: Vec<u32> = SHAPES.iter().map(|(format, _)| *format).collect();
        let expected: Vec<u32> = (3..=FORMAT).collect();
        assert_eq!(
            formats, expected,
            "an entry of `SHAPES` for each format to `FORMAT`"
        );
        assert_eq!(
            SHAPES.last().map(|(_, shape)| *shape),
            Some(shape),
            "the store's shape is not format {FORMAT}'s: raise `FORMAT` and add its entry"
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

    /// Returns each file under `directory`, in order.
    fn files(directory: &Path) -> Vec<std::path::PathBuf> {
        let mut files = Vec::new();
        for entry in std::fs::read_dir(directory).expect("a directory") {
            let path = entry.expect("an entry").path();
            match path.is_dir() {
                true => files.extend(self::files(&path)),
                false => files.push(path),
            }
        }
        files.sort();
        files
    }

    /// Copies each file under `from` to the same path under `to`, which holds nothing else.
    fn copy(from: &Path, to: &Path) {
        if to.exists() {
            std::fs::remove_dir_all(to).expect("removed");
        }
        for file in files(from) {
            let copied = to.join(file.strip_prefix(from).expect("under `from`"));
            std::fs::create_dir_all(copied.parent().expect("a directory")).expect("created");
            std::fs::copy(&file, &copied).expect("copied");
        }
    }

    /// Flips bytes through the files that hold the events, fjall's journals and [`WRITTEN`], at
    /// up to 128 places in each. fjall's keyspace manifests are left whole: lsm-tree panics on
    /// some damaged bytes of them, which [`Store::open`] refuses as corrupt, and on others
    /// allocates as much as their damaged lengths say, which aborts the process.
    #[test]
    fn a_store_whose_events_have_a_flipped_byte_is_refused_as_corrupt_or_reads_as_written() {
        let opened = Opened::new();
        for time in 0..8_u8 {
            let batch = [note("a", Some(time)), note(&time.to_string(), Some(1))];
            opened.append(u64::from(time), &batch).expect("appended");
        }
        let written = opened.log();
        let Opened { store, directory } = opened;
        drop(store);
        let pristine = tempfile::tempdir().expect("a directory");
        copy(directory.path(), pristine.path());
        let events = |file: &Path| {
            let named = file.file_name().and_then(|name| name.to_str());
            file.extension().is_some_and(|extension| extension == "jnl") || named == Some(WRITTEN)
        };
        for file in files(pristine.path())
            .into_iter()
            .filter(|file| events(file))
        {
            let bytes = std::fs::read(&file).expect("read");
            let damaged = directory
                .path()
                .join(file.strip_prefix(pristine.path()).expect("under it"));
            for at in (0..bytes.len()).step_by((bytes.len() / 128).max(1)) {
                copy(pristine.path(), directory.path());
                let mut flipped = bytes.clone();
                flipped[at] ^= 0xff;
                std::fs::write(&damaged, flipped).expect("written");
                let read = Store::open(directory.path()).and_then(|store| logged(&store));
                let at = format!("{} at {at}", damaged.display());
                match read {
                    Ok(records) => assert_eq!(records, written, "{at}"),
                    Err(error) => assert!(error.unreadable().is_some(), "{at}: {error:?}"),
                }
            }
        }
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
        let opened = Store::open(directory.path());
        assert!(opened.is_err_and(|error| error.unreadable().is_some()));
    }
}
