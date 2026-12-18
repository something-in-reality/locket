//! The store of a member, one fjall database: the Raft log and vote, and the state the log's
//! commands build — the events, the newest event of each key, the events that name each body,
//! and the bodies each held under a generation.
//!
//! | keyspace | key | value |
//! |---|---|---|
//! | `log` | Raft index | a Raft entry |
//! | `meta` | a name | the vote, the committed, purged and applied ids, the membership, the position, the node |
//! | `events` | topic, 0, offset | [`Stored`] |
//! | `newest` | topic, 0, key | its newest offset, and whether that event has a value |
//! | `references` | hash, offset | the topic of the event at the offset, which names the body |
//! | `bodies` | hash | the generation the body is stored under |
//! | `released` | hash | when the last event naming it was deleted, or it was held |
//!
//! Applying a command is deterministic: every member that applies the same commands holds the
//! same state. Each command is applied in one batch, with the id of its entry.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use fjall::{Keyspace, KeyspaceCreateOptions, PersistMode, Readable as _};
use schema::database::{Body, Conflict, Hash, Offset, Put, Record};
use schema::{Principal, Retention, TopicName};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::error::Result;
use crate::raft::{Entry, LogId, Membership, StoredMembership, Vote};

/// How long a body that no retained event names is kept: a day, in milliseconds.
pub(crate) const GRACE: u64 = 24 * 60 * 60 * 1000;

/// The number of events a read of a topic returns at most.
pub(crate) const PAGE: usize = 256;

/// The number of bytes of values a read of a topic returns at most, past its first event.
const PAGE_BYTES: usize = 4 << 20;

/// A command of the Raft log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Command {
    /// Appends `batch` by `author` at `time`, the leader's, if every put's condition holds.
    Append {
        author: Principal,
        time: u64,
        batch: Vec<Put<Held>>,
    },
    /// Holds each body of `hashes` for a day from `time`, under a new generation where it has
    /// none.
    Hold { time: u64, hashes: Vec<Hash> },
    /// Deletes what the retention of each topic of `topics` no longer keeps at `time`, appending
    /// the removals it requires by `author`, and forgets the bodies released a day before.
    Retain {
        author: Principal,
        time: u64,
        topics: BTreeMap<TopicName, Retention>,
    },
}

impl std::fmt::Display for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Command::Append { author, batch, .. } => {
                write!(f, "append of {} by {author}", batch.len())
            }
            Command::Hold { hashes, .. } => write!(f, "hold of {}", hashes.len()),
            Command::Retain { time, .. } => write!(f, "retain at {time}"),
        }
    }
}

/// A body as an appended event names it: the body, and the generation it is stored under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Held {
    pub(crate) body: Body,
    pub(crate) generation: u64,
}

/// What applying a command answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Applied {
    /// The batch was appended from this offset.
    Appended(Offset),
    /// A put's condition did not hold, and nothing was appended.
    Conflict(Conflict),
    /// A body of the batch is no longer stored under the generation it names, and nothing was
    /// appended.
    Released(Hash),
    /// The bodies are held, each under this generation.
    Held(Vec<u64>),
    /// The command changed what its retention required, or Raft's own entry was applied.
    Done,
}

/// An event as the store keeps it, under its topic and offset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Stored {
    pub(crate) key: String,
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

/// The last event's offset and time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Position {
    offset: Offset,
    time: u64,
}

/// One frame of a snapshot file.
#[derive(Debug, Serialize, Deserialize)]
enum Frame {
    Position(Position),
    Event(TopicName, Offset, Stored),
    Body(Hash, u64),
    Released(Hash, u64),
}

/// The store of a member.
pub(crate) struct Store {
    database: fjall::Database,
    log: Keyspace,
    meta: Keyspace,
    events: Keyspace,
    newest: Keyspace,
    references: Keyspace,
    bodies: Keyspace,
    released: Keyspace,
    /// The offset of the last applied event, published after each command is applied.
    applied: watch::Sender<Offset>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("applied", &*self.applied.borrow())
            .finish_non_exhaustive()
    }
}

/// The names of the values of `meta`.
const VOTE: &str = "vote";
const COMMITTED: &str = "committed";
const PURGED: &str = "purged";
const APPLIED: &str = "applied";
const MEMBERSHIP: &str = "membership";
const POSITION: &str = "position";
const NODE: &str = "node";

impl Store {
    /// Opens the store in `directory`, creating it with the node id `node` if it holds none.
    ///
    /// # Errors
    ///
    /// Returns the store's failure to open.
    pub(crate) fn open(directory: &Path, node: u64) -> Result<Store> {
        let database = crate::blocking(|| fjall::Database::builder(directory).open())?;
        let keyspace = |name: &str| database.keyspace(name, KeyspaceCreateOptions::default);
        let store = Store {
            log: keyspace("log")?,
            meta: keyspace("meta")?,
            events: keyspace("events")?,
            newest: keyspace("newest")?,
            references: keyspace("references")?,
            bodies: keyspace("bodies")?,
            released: keyspace("released")?,
            database,
            applied: watch::Sender::new(Offset::ZERO),
        };
        if store.get::<u64>(&store.meta, NODE)?.is_none() {
            store.meta.insert(NODE, schema::encode(&node))?;
            store.database.persist(PersistMode::SyncData)?;
        }
        store.applied.send_replace(store.position()?.offset);
        Ok(store)
    }

    /// Writes what the store holds to disk, and returns once it is there.
    pub(crate) fn persist(&self) -> Result<()> {
        self.database.persist(PersistMode::SyncAll)?;
        Ok(())
    }

    /// Returns the store's node id.
    pub(crate) fn node(&self) -> Result<u64> {
        let node = self.get(&self.meta, NODE)?;
        node.ok_or_else(|| invalid_data("store has no node id"))
    }

    /// Returns a receiver of the offset of the last applied event.
    pub(crate) fn applied(&self) -> watch::Receiver<Offset> {
        self.applied.subscribe()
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

    // The Raft log.

    /// Returns the saved vote.
    pub(crate) fn vote(&self) -> Result<Option<Vote>> {
        self.get(&self.meta, VOTE)
    }

    /// Saves `vote`, on disk once this returns.
    pub(crate) fn save_vote(&self, vote: &Vote) -> Result<()> {
        self.meta.insert(VOTE, schema::encode(vote))?;
        crate::blocking(|| self.database.persist(PersistMode::SyncData))?;
        Ok(())
    }

    /// Returns the saved committed log id.
    pub(crate) fn committed(&self) -> Result<Option<LogId>> {
        Ok(self.get::<Option<LogId>>(&self.meta, COMMITTED)?.flatten())
    }

    /// Saves `committed`.
    pub(crate) fn save_committed(&self, committed: Option<&LogId>) -> Result<()> {
        self.meta.insert(COMMITTED, schema::encode(&committed))?;
        Ok(())
    }

    /// Returns the id of the last purged entry, and of the last entry.
    pub(crate) fn log_state(&self) -> Result<(Option<LogId>, Option<LogId>)> {
        let purged = self.get::<Option<LogId>>(&self.meta, PURGED)?.flatten();
        let last = match self.log.last_key_value() {
            Some(guard) => Some(decode::<Entry>(&guard.into_inner()?.1)?.log_id),
            None => purged,
        };
        Ok((purged, last))
    }

    /// Returns the entries whose indexes are in `from..until`.
    pub(crate) fn entries(&self, from: u64, until: u64) -> Result<Vec<Entry>> {
        let range = self.log.range(from.to_be_bytes()..until.to_be_bytes());
        range.map(|guard| decode(&guard.into_inner()?.1)).collect()
    }

    /// Appends `entries` to the log, on disk once this returns.
    pub(crate) fn append(&self, entries: impl IntoIterator<Item = Entry>) -> Result<()> {
        let mut batch = self.database.batch();
        for entry in entries {
            let index = entry.log_id.index.to_be_bytes();
            batch.insert(&self.log, index, schema::encode(&entry));
        }
        batch.commit()?;
        crate::blocking(|| self.database.persist(PersistMode::SyncData))?;
        Ok(())
    }

    /// Deletes the entries after `last`, or every entry if `last` is `None`.
    pub(crate) fn truncate_after(&self, last: Option<&LogId>) -> Result<()> {
        let from = last.map_or(0, |last| last.index + 1);
        self.remove_range(&self.log, from.to_be_bytes()..)?;
        Ok(())
    }

    /// Deletes the entries up to `upto`, which is the last purged entry once this returns.
    pub(crate) fn purge(&self, upto: &LogId) -> Result<()> {
        self.meta.insert(PURGED, schema::encode(&Some(upto)))?;
        self.remove_range(&self.log, ..=upto.index.to_be_bytes())?;
        Ok(())
    }

    /// Removes every key of `keyspace` in `range`.
    fn remove_range<R: std::ops::RangeBounds<[u8; 8]>>(
        &self,
        keyspace: &Keyspace,
        range: R,
    ) -> Result<()> {
        let mut batch = self.database.batch();
        for guard in keyspace.range(range) {
            batch.remove(keyspace, guard.key()?);
        }
        batch.commit()?;
        Ok(())
    }

    // The state.

    /// Returns the id of the last applied entry, and the membership it applied last.
    pub(crate) fn applied_state(&self) -> Result<(Option<LogId>, StoredMembership)> {
        let applied = self.get::<Option<LogId>>(&self.meta, APPLIED)?.flatten();
        let membership = self.get(&self.meta, MEMBERSHIP)?.unwrap_or_default();
        Ok((applied, membership))
    }

    /// Returns the position of the last applied event.
    fn position(&self) -> Result<Position> {
        Ok(self.get(&self.meta, POSITION)?.unwrap_or_default())
    }

    /// Applies the membership `membership` of the entry `id`.
    pub(crate) fn apply_membership(&self, id: &LogId, membership: Membership) -> Result<()> {
        let mut batch = self.database.batch();
        let stored = StoredMembership::new(Some(*id), membership);
        batch.insert(&self.meta, MEMBERSHIP, schema::encode(&stored));
        batch.insert(&self.meta, APPLIED, schema::encode(&Some(id)));
        batch.commit()?;
        Ok(())
    }

    /// Applies an entry without a command: a leader's blank entry.
    pub(crate) fn apply_blank(&self, id: &LogId) -> Result<()> {
        self.meta.insert(APPLIED, schema::encode(&Some(id)))?;
        Ok(())
    }

    /// Applies `command`, the command of the entry `id`, and returns its answer and each body the
    /// events it appended name, with its generation.
    pub(crate) fn apply(
        &self,
        id: &LogId,
        command: &Command,
    ) -> Result<(Applied, Vec<(Hash, u64)>)> {
        let mut change = Change::new(self, self.position()?);
        let applied = match command {
            Command::Append {
                author,
                time,
                batch,
            } => change.append(author, *time, batch)?,
            Command::Hold { time, hashes } => change.hold(id.index, *time, hashes)?,
            Command::Retain {
                author,
                time,
                topics,
            } => change.retain(author, *time, topics)?,
        };
        let (offset, named) = (change.position.offset, change.named.clone());
        let mut batch = self.database.batch();
        change.write(&mut batch);
        batch.insert(&self.meta, APPLIED, schema::encode(&Some(id)));
        batch.commit()?;
        self.applied.send_replace(offset);
        Ok((applied, named))
    }

    /// Returns the newest offset of `key` of `topic` as a put expects it: its newest event's
    /// offset if that event has a value, and [`Offset::ZERO`] otherwise.
    pub(crate) fn expected(&self, topic: &TopicName, key: &str) -> Result<Offset> {
        let newest = self.newest_of(topic, key)?;
        Ok(newest
            .filter(|(_, valued)| *valued)
            .map_or(Offset::ZERO, |(offset, _)| offset))
    }

    /// Returns the offset of the newest event of `key` of `topic`, and whether it has a value.
    fn newest_of(&self, topic: &TopicName, key: &str) -> Result<Option<(Offset, bool)>> {
        let value = self.newest.get(keyed(topic, key))?;
        value.map(|value| newest_value(&value)).transpose()
    }

    /// Returns the generation the body `hash` is stored under, if it is held.
    pub(crate) fn generation(&self, hash: &Hash) -> Result<Option<u64>> {
        let value = self.bodies.get(hash.0)?;
        value.map(|value| u64_of(&value)).transpose()
    }

    /// Returns the topics of the retained events that name the body `hash`.
    pub(crate) fn naming(&self, hash: &Hash) -> Result<BTreeSet<TopicName>> {
        let mut topics = BTreeSet::new();
        for guard in self.references.prefix(hash.0) {
            let (_, topic) = guard.into_inner()?;
            topics.insert(topic_of(&topic)?);
        }
        Ok(topics)
    }

    /// Returns each held body and its generation.
    pub(crate) fn held(&self) -> Result<Vec<(Hash, u64)>> {
        let held = self.bodies.iter().map(|guard| {
            let (hash, generation) = guard.into_inner()?;
            let hash = Hash::try_from(&hash[..]).map_err(io::Error::other)?;
            Ok((hash, u64_of(&generation)?))
        });
        held.collect()
    }

    /// Returns a view of the store as it is now, which later commands do not change.
    pub(crate) fn view(&self) -> View {
        View {
            snapshot: self.database.snapshot(),
            events: self.events.clone(),
            newest: self.newest.clone(),
            meta: self.meta.clone(),
            bodies: self.bodies.clone(),
            released: self.released.clone(),
        }
    }

    /// Replaces the state with the frames `read` yields, the state of the entry `id` with
    /// `membership`.
    ///
    /// # Errors
    ///
    /// Returns the failure to read a frame, or the store's.
    pub(crate) fn install(
        &self,
        read: &mut impl io::Read,
        id: Option<LogId>,
        membership: &StoredMembership,
    ) -> Result<()> {
        let mut batch = self.database.batch();
        for keyspace in [
            &self.events,
            &self.newest,
            &self.references,
            &self.bodies,
            &self.released,
        ] {
            for guard in keyspace.iter() {
                batch.remove(keyspace, guard.key()?);
            }
        }
        let mut newest: BTreeMap<(TopicName, String), (Offset, bool)> = BTreeMap::new();
        let mut position = Position::default();
        while let Some(frame) = read_frame::<Frame>(read)? {
            match frame {
                Frame::Position(read) => position = read,
                Frame::Event(topic, offset, stored) => {
                    if let Some(body) = stored.body {
                        let key = [&body.hash.0[..], &u64::from(offset).to_be_bytes()].concat();
                        batch.insert(&self.references, key, topic.as_str().as_bytes());
                    }
                    newest.insert(
                        (topic.clone(), stored.key.clone()),
                        (offset, stored.value.is_some()),
                    );
                    batch.insert(
                        &self.events,
                        event_key(&topic, offset),
                        schema::encode(&stored),
                    );
                }
                Frame::Body(hash, generation) => {
                    batch.insert(&self.bodies, hash.0, generation.to_be_bytes());
                }
                Frame::Released(hash, time) => {
                    batch.insert(&self.released, hash.0, time.to_be_bytes());
                }
            }
        }
        for ((topic, key), (offset, valued)) in newest {
            let mut value = u64::from(offset).to_be_bytes().to_vec();
            value.push(u8::from(valued));
            batch.insert(&self.newest, keyed(&topic, &key), value);
        }
        batch.insert(&self.meta, POSITION, schema::encode(&position));
        batch.insert(&self.meta, APPLIED, schema::encode(&id));
        batch.insert(&self.meta, MEMBERSHIP, schema::encode(membership));
        batch.commit()?;
        self.applied.send_replace(position.offset);
        Ok(())
    }
}

/// A view of the store as it was when it was taken.
pub(crate) struct View {
    snapshot: fjall::Snapshot,
    events: Keyspace,
    newest: Keyspace,
    meta: Keyspace,
    bodies: Keyspace,
    released: Keyspace,
}

impl View {
    /// Returns the id of the last applied entry and the membership it applied last, as the view
    /// holds them.
    pub(crate) fn applied_state(&self) -> Result<(Option<LogId>, StoredMembership)> {
        let get = |key: &str| self.snapshot.get(&self.meta, key);
        let applied = get(APPLIED)?
            .map(|value| decode::<Option<LogId>>(&value))
            .transpose()?;
        let membership = get(MEMBERSHIP)?.map(|value| decode(&value)).transpose()?;
        Ok((applied.flatten(), membership.unwrap_or_default()))
    }

    /// Returns the offset of the last event the view holds.
    pub(crate) fn offset(&self) -> Result<Offset> {
        let position = self.snapshot.get(&self.meta, POSITION)?;
        let position = position
            .map(|value| decode::<Position>(&value))
            .transpose()?;
        Ok(position.unwrap_or_default().offset)
    }

    /// Returns the events of `topic`, or of its key `key` alone, after `after` and at or before
    /// `upto`, in order, scanning at most [`PAGE`] events and [`PAGE_BYTES`] of values; the offset
    /// the scan reached, which is `upto` once it has scanned them all; and whether it found any
    /// event of the topic.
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
            if key.is_none_or(|key| stored.key == key) {
                records.push(stored.record(topic, offset));
            }
            found = true;
        }
        Ok((records, upto, found))
    }

    /// Returns the newest event of each key of `topic`, or of its key `key` alone, that has a
    /// value, in order.
    pub(crate) fn newest(&self, topic: &TopicName, key: Option<&str>) -> Result<Vec<Record>> {
        let mut offsets = Vec::new();
        let mut keep = |value: &[u8]| {
            let (offset, valued) = newest_value(value)?;
            if valued {
                offsets.push(offset);
            }
            Ok::<_, crate::Error>(())
        };
        match key {
            Some(key) => {
                if let Some(value) = self.snapshot.get(&self.newest, keyed(topic, key))? {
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

    /// Writes the state the view holds to `write`, as the frames [`Store::install`] reads.
    ///
    /// # Errors
    ///
    /// Returns the failure to write, or the store's.
    pub(crate) fn write(&self, write: &mut impl io::Write) -> Result<()> {
        let position = self.snapshot.get(&self.meta, POSITION)?;
        let position = position.map(|value| decode(&value)).transpose()?;
        write_frame(write, &Frame::Position(position.unwrap_or_default()))?;
        for guard in self.snapshot.iter(&self.events) {
            let (key, value) = guard.into_inner()?;
            let (topic, offset) = event_of(&key)?;
            write_frame(write, &Frame::Event(topic, offset, decode(&value)?))?;
        }
        for (keyspace, frame) in [
            (&self.bodies, Frame::Body as fn(Hash, u64) -> Frame),
            (&self.released, Frame::Released),
        ] {
            for guard in self.snapshot.iter(keyspace) {
                let (hash, number) = guard.into_inner()?;
                let hash = Hash::try_from(&hash[..]).map_err(io::Error::other)?;
                write_frame(write, &frame(hash, u64_of(&number)?))?;
            }
        }
        Ok(())
    }
}

/// Writes `value` to `write` as one frame: the length of its postcard encoding, four bytes
/// little-endian, then the encoding.
pub(crate) fn write_frame<T: Serialize>(write: &mut impl io::Write, value: &T) -> Result<()> {
    let bytes = schema::encode(value);
    let length = u32::try_from(bytes.len()).map_err(io::Error::other)?;
    write
        .write_all(&length.to_le_bytes())
        .map_err(crate::Error::Store)?;
    write.write_all(&bytes).map_err(crate::Error::Store)?;
    Ok(())
}

/// Reads one frame that [`write_frame`] wrote from `read`, or `None` at its end.
pub(crate) fn read_frame<T: DeserializeOwned>(read: &mut impl io::Read) -> Result<Option<T>> {
    let mut length = [0; 4];
    match read.read_exact(&mut length) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(crate::Error::Store(error)),
    }
    let mut bytes = vec![0; usize::try_from(u32::from_le_bytes(length)).unwrap_or(usize::MAX)];
    read.read_exact(&mut bytes).map_err(crate::Error::Store)?;
    decode(&bytes).map(Some)
}

/// The changes a command makes to the store, applied in one batch: what it reads sees the store
/// before the command, and what the command itself wrote.
struct Change<'a> {
    store: &'a Store,
    position: Position,
    events: BTreeMap<(TopicName, Offset), Option<Stored>>,
    newest: BTreeMap<(TopicName, String), Option<(Offset, bool)>>,
    references: BTreeMap<(Hash, Offset), Option<TopicName>>,
    bodies: BTreeMap<Hash, Option<u64>>,
    released: BTreeMap<Hash, Option<u64>>,
    named: Vec<(Hash, u64)>,
}

impl<'a> Change<'a> {
    fn new(store: &'a Store, position: Position) -> Change<'a> {
        Change {
            store,
            position,
            events: BTreeMap::new(),
            newest: BTreeMap::new(),
            references: BTreeMap::new(),
            bodies: BTreeMap::new(),
            released: BTreeMap::new(),
            named: Vec::new(),
        }
    }

    /// Returns the offset of the newest event of `key` of `topic`, and whether it has a value.
    fn newest(&self, topic: &TopicName, key: &str) -> Result<Option<(Offset, bool)>> {
        match self.newest.get(&(topic.clone(), key.to_owned())) {
            Some(changed) => Ok(*changed),
            None => self.store.newest_of(topic, key),
        }
    }

    /// Returns the generation of the body `hash`.
    fn generation(&self, hash: &Hash) -> Result<Option<u64>> {
        match self.bodies.get(hash) {
            Some(changed) => Ok(*changed),
            None => self.store.generation(hash),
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

    /// Adds the event `stored` of `topic` at the next offset.
    fn add(&mut self, topic: &TopicName, stored: Stored) {
        let offset = self.position.offset.next();
        self.position = Position {
            offset,
            time: self.position.time.max(stored.time),
        };
        let key = (topic.clone(), stored.key.clone());
        self.newest
            .insert(key, Some((offset, stored.value.is_some())));
        if let Some(body) = stored.body {
            self.references
                .insert((body.hash, offset), Some(topic.clone()));
            self.released.insert(body.hash, None);
        }
        self.events.insert((topic.clone(), offset), Some(stored));
    }

    /// Deletes the event `stored` of `topic` at `offset`, and releases its body if no other
    /// event names it, at `time`.
    fn delete(
        &mut self,
        topic: &TopicName,
        offset: Offset,
        stored: &Stored,
        time: u64,
    ) -> Result<()> {
        self.events.insert((topic.clone(), offset), None);
        if let Some(body) = stored.body {
            self.references.insert((body.hash, offset), None);
            if !self.is_named(&body.hash)? {
                self.released.insert(body.hash, Some(time));
            }
        }
        Ok(())
    }

    /// Appends `batch` by `author` at `time` if every condition holds.
    fn append(&mut self, author: &Principal, time: u64, batch: &[Put<Held>]) -> Result<Applied> {
        for (index, put) in batch.iter().enumerate() {
            let Some(expected) = put.expected else {
                continue;
            };
            let newest = self.store.expected(&put.topic, &put.key)?;
            if newest != expected {
                let index = u32::try_from(index).expect("a batch has at most 256 puts");
                return Ok(Applied::Conflict(Conflict { index, newest }));
            }
        }
        for held in batch.iter().filter_map(|put| put.body.as_ref()) {
            if self.store.generation(&held.body.hash)? != Some(held.generation) {
                return Ok(Applied::Released(held.body.hash));
            }
        }
        let time = time.max(self.position.time);
        let first = self.position.offset.next();
        for put in batch {
            let stored = Stored {
                key: put.key.clone(),
                value: put.value.clone(),
                body: put.body.map(|held| held.body),
                author: author.clone(),
                time,
            };
            if let Some(held) = put.body {
                self.named.push((held.body.hash, held.generation));
            }
            self.add(&put.topic, stored);
        }
        Ok(Applied::Appended(first))
    }

    /// Holds each body of `hashes` for a day from `time`, under the generation `index` where it
    /// has none.
    fn hold(&mut self, index: u64, time: u64, hashes: &[Hash]) -> Result<Applied> {
        let mut generations = Vec::with_capacity(hashes.len());
        for hash in hashes {
            let generation = match self.generation(hash)? {
                Some(generation) => generation,
                None => {
                    self.bodies.insert(*hash, Some(index));
                    index
                }
            };
            if !self.is_named(hash)? {
                self.released.insert(*hash, Some(time));
            }
            generations.push(generation);
        }
        Ok(Applied::Held(generations))
    }

    /// Deletes what each topic's retention no longer keeps at `time`, appends the removals that
    /// requires by `author`, and forgets each body released a day before `time`.
    fn retain(
        &mut self,
        author: &Principal,
        time: u64,
        topics: &BTreeMap<TopicName, Retention>,
    ) -> Result<Applied> {
        let time = time.max(self.position.time);
        let mut removed = Vec::new();
        for (topic, retention) in topics {
            match retention {
                Retention::Forever => {}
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
                        let newest = self.newest(topic, &stored.key)?;
                        if newest.map(|(newest, _)| newest) == Some(offset) {
                            let slot = (topic.clone(), stored.key.clone());
                            if stored.value.is_some() {
                                removed.push(slot);
                            } else {
                                self.newest.insert(slot, None);
                            }
                        }
                    }
                }
                Retention::Compact => {
                    for guard in self.store.events.prefix(topic_prefix(topic)) {
                        let (key, value) = guard.into_inner()?;
                        let stored: Stored = decode(&value)?;
                        let offset = offset_of(&key)?;
                        let newest = self.newest(topic, &stored.key)?;
                        if newest.map(|(newest, _)| newest) != Some(offset) {
                            self.delete(topic, offset, &stored, time)?;
                        }
                    }
                }
            }
        }
        for (topic, key) in removed {
            let removal = Stored {
                key,
                value: None,
                body: None,
                author: author.clone(),
                time,
            };
            self.add(&topic, removal);
        }
        let forgotten: Vec<Hash> = self
            .store
            .released
            .iter()
            .map(|guard| {
                let (hash, released) = guard.into_inner()?;
                Ok((
                    Hash::try_from(&hash[..]).map_err(io::Error::other)?,
                    u64_of(&released)?,
                ))
            })
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .filter(|(hash, released)| {
                released.saturating_add(GRACE) < time && !self.released.contains_key(hash)
            })
            .map(|(hash, _)| hash)
            .collect();
        for hash in forgotten {
            self.released.insert(hash, None);
            self.bodies.insert(hash, None);
        }
        Ok(Applied::Done)
    }

    /// Writes the changes into `batch`.
    fn write(self, batch: &mut fjall::OwnedWriteBatch) {
        let store = self.store;
        for ((topic, offset), stored) in self.events {
            let key = event_key(&topic, offset);
            match stored {
                Some(stored) => batch.insert(&store.events, key, schema::encode(&stored)),
                None => batch.remove(&store.events, key),
            }
        }
        for ((topic, key), newest) in self.newest {
            let key = keyed(&topic, &key);
            match newest {
                Some((offset, valued)) => {
                    let mut value = u64::from(offset).to_be_bytes().to_vec();
                    value.push(u8::from(valued));
                    batch.insert(&store.newest, key, value);
                }
                None => batch.remove(&store.newest, key),
            }
        }
        for ((hash, offset), topic) in self.references {
            let key = [&hash.0[..], &u64::from(offset).to_be_bytes()].concat();
            match topic {
                Some(topic) => batch.insert(&store.references, key, topic.as_str().as_bytes()),
                None => batch.remove(&store.references, key),
            }
        }
        for (hash, generation) in self.bodies {
            match generation {
                Some(generation) => batch.insert(&store.bodies, hash.0, generation.to_be_bytes()),
                None => batch.remove(&store.bodies, hash.0),
            }
        }
        for (hash, released) in self.released {
            match released {
                Some(time) => batch.insert(&store.released, hash.0, time.to_be_bytes()),
                None => batch.remove(&store.released, hash.0),
            }
        }
        batch.insert(&store.meta, POSITION, schema::encode(&self.position));
    }
}

/// Returns the value postcard encodes in `bytes`, or the store's error.
fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    schema::decode(bytes)
        .map_err(|error| crate::Error::Store(io::Error::new(io::ErrorKind::InvalidData, error)))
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
    key.extend_from_slice(&u64::from(offset).to_be_bytes());
    key
}

/// Returns the key of the newest event of `key` of `topic`.
fn keyed(topic: &TopicName, key: &str) -> Vec<u8> {
    let mut keyed = topic_prefix(topic);
    keyed.extend_from_slice(key.as_bytes());
    keyed
}

/// Returns the store's error for stored bytes that are not in the store's layout.
fn invalid_data(message: &'static str) -> crate::Error {
    crate::Error::Store(io::Error::new(io::ErrorKind::InvalidData, message))
}

/// Returns the offset in the last eight big-endian bytes of `key`, the key of an event or of a
/// reference to a body.
fn offset_of(key: &[u8]) -> Result<Offset> {
    let offset = key
        .last_chunk()
        .ok_or_else(|| invalid_data("malformed stored key"))?;
    Ok(Offset::from(u64::from_be_bytes(*offset)))
}

/// Returns the topic and the offset of the event whose key is `key`.
fn event_of(key: &[u8]) -> Result<(TopicName, Offset)> {
    let (prefix, offset) = key
        .split_last_chunk()
        .ok_or_else(|| invalid_data("malformed event key"))?;
    let topic = prefix
        .strip_suffix(&[0])
        .ok_or_else(|| invalid_data("malformed event key"))?;
    Ok((topic_of(topic)?, Offset::from(u64::from_be_bytes(*offset))))
}

/// Returns the number in the first eight big-endian bytes of `bytes`.
fn u64_of(bytes: &[u8]) -> Result<u64> {
    let number = bytes
        .first_chunk()
        .ok_or_else(|| invalid_data("malformed stored number"))?;
    Ok(u64::from_be_bytes(*number))
}

/// Returns the offset and whether it has a value, of a value of `newest`.
fn newest_value(value: &[u8]) -> Result<(Offset, bool)> {
    let Some((offset, &[valued])) = value.split_first_chunk() else {
        return Err(invalid_data("malformed newest value"));
    };
    Ok((Offset::from(u64::from_be_bytes(*offset)), valued == 1))
}

/// Returns the topic named by `bytes`.
fn topic_of(bytes: &[u8]) -> Result<TopicName> {
    let text = std::str::from_utf8(bytes).map_err(io::Error::other)?;
    Ok(text.parse().map_err(io::Error::other)?)
}

#[cfg(test)]
mod tests {
    use openraft::impls::leader_id_adv::LeaderId;
    use schema::database::Body;

    use super::*;

    const NOTES: TopicName = TopicName::from_static("test:notes@1");

    /// A store in a directory of its own, and the index of the next entry it applies.
    struct Opened {
        store: Store,
        index: u64,
        _directory: tempfile::TempDir,
    }

    impl Opened {
        fn new() -> Opened {
            let directory = tempfile::tempdir().expect("a directory");
            let store = Store::open(directory.path(), 7).expect("the store opens");
            Opened {
                store,
                index: 0,
                _directory: directory,
            }
        }

        /// Applies `command` as the next entry.
        fn apply(&mut self, command: &Command) -> Applied {
            self.index += 1;
            let leader = LeaderId {
                term: 1,
                node_id: 7,
            };
            let id = LogId::new(leader, self.index);
            self.store.apply(&id, command).expect("applied").0
        }

        /// Appends `batch` at `time`.
        fn append(&mut self, time: u64, batch: Vec<Put<Held>>) -> Applied {
            let author = Principal::Operator;
            self.apply(&Command::Append {
                author,
                time,
                batch,
            })
        }

        /// Returns every event of [`NOTES`] as its key, value and body.
        fn notes(&self) -> Vec<(String, Option<Vec<u8>>, Option<Body>)> {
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
    }

    fn note(key: &str, value: Option<u8>) -> Put<Held> {
        Put {
            topic: NOTES,
            key: key.to_owned(),
            value: value.map(|value| vec![value]),
            body: None,
            expected: None,
        }
    }

    #[test]
    fn a_put_expects_its_keys_newest_value_offset_or_zero() {
        let mut opened = Opened::new();
        let first = opened.append(0, vec![note("a", Some(1))]);
        assert_eq!(first, Applied::Appended(Offset::from(1)));
        let stale = opened.append(
            0,
            vec![
                note("b", Some(1)),
                note("a", Some(2)).expected(Offset::ZERO),
            ],
        );
        let conflict = Conflict {
            index: 1,
            newest: Offset::from(1),
        };
        assert_eq!(stale, Applied::Conflict(conflict));
        assert_eq!(
            opened.append(0, vec![note("a", None).expected(Offset::from(1))]),
            Applied::Appended(Offset::from(2))
        );
        let created = opened.append(0, vec![note("a", Some(3)).expected(Offset::ZERO)]);
        assert_eq!(created, Applied::Appended(Offset::from(3)));
        assert_eq!(opened.notes().len(), 3);
    }

    #[test]
    fn a_period_deletes_what_it_outlives_and_removes_a_newest_value() {
        let mut opened = Opened::new();
        let topics = BTreeMap::from([(NOTES, Retention::Period(60))]);
        opened.append(0, vec![note("old", Some(1)), note("both", Some(1))]);
        opened.append(50_000, vec![note("both", Some(2))]);
        let retain = |time| Command::Retain {
            author: Principal::Operator,
            time,
            topics: topics.clone(),
        };
        opened.apply(&retain(70_000));
        let kept = vec![
            ("both".to_owned(), Some(vec![2]), None),
            ("old".to_owned(), None, None),
        ];
        assert_eq!(opened.notes(), kept);
        opened.apply(&retain(200_000));
        assert_eq!(opened.notes(), vec![("both".to_owned(), None, None)]);
        assert_eq!(
            opened.store.expected(&NOTES, "old").expect("an offset"),
            Offset::ZERO
        );
    }

    #[test]
    fn compaction_keeps_the_newest_event_of_each_key_removals_included() {
        let mut opened = Opened::new();
        opened.append(
            0,
            vec![
                note("a", Some(1)),
                note("b", Some(1)),
                note("a", Some(2)),
                note("b", None),
            ],
        );
        let topics = BTreeMap::from([(NOTES, Retention::Compact)]);
        opened.apply(&Command::Retain {
            author: Principal::Operator,
            time: 0,
            topics,
        });
        let kept = vec![
            ("a".to_owned(), Some(vec![2]), None),
            ("b".to_owned(), None, None),
        ];
        assert_eq!(opened.notes(), kept);
    }

    #[test]
    fn a_body_lives_while_named_and_a_day_after_under_one_generation() {
        let mut opened = Opened::new();
        let body = Body {
            hash: Hash::of(b"body"),
            size: 4,
        };
        let held = opened.apply(&Command::Hold {
            time: 0,
            hashes: vec![body.hash],
        });
        assert_eq!(held, Applied::Held(vec![1]));
        let named = |generation| Put {
            body: Some(Held { body, generation }),
            ..note("a", Some(1))
        };
        assert_eq!(
            opened.append(0, vec![named(9)]),
            Applied::Released(body.hash)
        );
        assert!(matches!(
            opened.append(0, vec![named(1)]),
            Applied::Appended(_)
        ));
        let again = opened.apply(&Command::Hold {
            time: 0,
            hashes: vec![body.hash],
        });
        assert_eq!(
            again,
            Applied::Held(vec![1]),
            "a held body keeps its generation"
        );
        let topics = BTreeMap::from([(NOTES, Retention::Period(1))]);
        let retain = |time| Command::Retain {
            author: Principal::Operator,
            time,
            topics: topics.clone(),
        };
        opened.apply(&retain(10_000));
        assert_eq!(
            opened.store.naming(&body.hash).expect("naming"),
            BTreeSet::new()
        );
        assert_eq!(
            opened.store.generation(&body.hash).expect("a generation"),
            Some(1)
        );
        opened.apply(&retain(10_000 + GRACE + 1));
        assert_eq!(
            opened.store.generation(&body.hash).expect("a generation"),
            None
        );
        let renewed = opened.apply(&Command::Hold {
            time: 0,
            hashes: vec![body.hash],
        });
        assert_eq!(
            renewed,
            Applied::Held(vec![opened.index]),
            "a forgotten body gets a new generation"
        );
    }

    #[test]
    fn a_snapshot_installs_the_state_it_was_written_from() {
        let mut opened = Opened::new();
        let body = Body {
            hash: Hash::of(b"body"),
            size: 4,
        };
        opened.apply(&Command::Hold {
            time: 0,
            hashes: vec![body.hash],
        });
        let named = Put {
            body: Some(Held {
                body,
                generation: 1,
            }),
            ..note("a", Some(1))
        };
        opened.append(5, vec![named, note("b", Some(2)), note("b", None)]);
        let mut written = Vec::new();
        opened.store.view().write(&mut written).expect("written");
        let other = Opened::new();
        let (applied, membership) = opened.store.applied_state().expect("a state");
        other
            .store
            .install(&mut written.as_slice(), applied, &membership)
            .expect("installed");
        assert_eq!(other.notes(), opened.notes());
        assert_eq!(other.store.applied_state().expect("a state").0, applied);
        assert_eq!(
            other.store.naming(&body.hash).expect("naming"),
            BTreeSet::from([NOTES])
        );
        assert_eq!(
            other.store.expected(&NOTES, "a").expect("an offset"),
            Offset::from(1)
        );
        assert_eq!(
            other.store.expected(&NOTES, "b").expect("an offset"),
            Offset::ZERO
        );
        let view = other.store.view();
        let newest = view.newest(&NOTES, None).expect("newest");
        assert_eq!(
            newest
                .iter()
                .map(|record| record.key.as_str())
                .collect::<Vec<_>>(),
            ["a"]
        );
    }
}
