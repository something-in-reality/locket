//! [`Machine`], the log's events in fjall, which is the state machine of its Raft group.
//!
//! The events are stored in the keyspaces of a generation. `<generation>.topic.<topic>` contains
//! a topic's events, each keyed by its offset's big-endian bytes, and `<generation>.key.<topic>`
//! contains each key's newest offset. The `state` keyspace stores the generation, the id of the
//! last applied entry, the membership, the log's counters, each topic's retention, and the newest
//! snapshot. A snapshot is installed into the next generation, which one batch of `state` then
//! makes current.
//!
//! An append is applied in one batch together with its entry's id. Compacting a topic to its
//! newest events and expiring its oldest events are passes over the topic, committed in bounded
//! batches before the batch with the entry's id; after a crash the pass is repeated, and produces
//! the same result. The journal is synced once per call of `apply`, before the responses to its
//! entries are sent. `apply` reads no clock, because each entry carries the time its leader
//! chose.
//!
//! A compacted topic contains one event for each key, including the empty key. A topic with a
//! period keeps each key's removal for one period after the key's newest event expires. The
//! expiry appends the removal, so a fold of the topic that began before the expiry and one that
//! begins after it contain the same keys.
//!
//! A subscription reads a topic through a [`Cut`], the topic as of one snapshot of the store, a
//! page at a time, and is woken when the topic's end changes ([`Machine::follow`]).
//!
//! A snapshot is a file of length-prefixed frames, written, sent and read one event at a time.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use fjall::{Database, Keyspace, KeyspaceCreateOptions, OwnedWriteBatch, PersistMode, Readable};
use futures::{Stream, TryStreamExt};
use openraft::entry::RaftEntry;
use openraft::storage::{ApplyResponder, EntryResponder, RaftStateMachine};
use openraft::{EntryPayload, OptionalSend, RaftSnapshotBuilder};
use parking_lot::{Mutex, RwLock, RwLockReadGuard};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::consensus::{
    Command, Entry, LogId, Membership, Outcome, Snapshot, SnapshotMeta, Types, decode, encode,
    minted,
};
use schema::log::Conflict;
use schema::{Principal, Retention, TopicName};

use crate::event::{Offset, Put, Record, When, from_key, to_key};

/// The kind of a topic's keyspace of events.
const EVENTS: &str = "topic";

/// The kind of a topic's keyspace of each key's newest offset.
const KEYS: &str = "key";

/// The key in `state` of the current generation, as eight big-endian bytes.
const GENERATION: &str = "generation";

/// The key in `state` of the id of the last applied entry.
const APPLIED: &str = "applied";

/// The key in `state` of the membership.
const MEMBERSHIP: &str = "membership";

/// The key in `state` of the offset of the next event.
const NEXT: &str = "next";

/// The key in `state` of the log's time, the time of the newest event.
const CLOCK: &str = "clock";

/// The key in `state` of the newest snapshot's metadata and file name.
const SNAPSHOT: &str = "snapshot";

/// The prefix of the keys in `state` of each topic's retention.
const KEEP: &str = "keep.";

/// The directory of the snapshots built and installed.
const SNAPSHOTS: &str = "snapshots";

/// The directory of the snapshots being received.
const INCOMING: &str = "incoming";

/// The suffix of a snapshot's file while it is being written.
const PARTIAL: &str = ".partial";

/// The maximum size in bytes of a batch of a pass or an install before it is committed.
const BATCH: usize = 4 << 20;

/// The maximum number of events in one page of a [`Cut`].
const PAGE_EVENTS: usize = 256;

/// The maximum number of bytes of events that one page of a [`Cut`] reads.
const PAGE_BYTES: usize = 4 << 20;

/// The maximum length of an event's key, in bytes: fjall's maximum key length, minus the prefix
/// of [`index_key`].
pub(crate) const MAX_KEY: usize = u16::MAX as usize - 1;

/// An event as stored in its topic's keyspace, under its offset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Stored {
    key: String,
    value: Option<Vec<u8>>,
    author: Principal,
    time: u64,
}

impl Stored {
    /// Returns this as the event of `topic` at `offset`.
    fn event(self, topic: &TopicName, offset: Offset) -> Record {
        Record {
            topic: topic.clone(),
            offset,
            key: self.key,
            value: self.value,
            author: self.author,
            time: self.time,
        }
    }
}

/// The log's two counters: the offset of the next event, and the log's time, which is the time
/// of the newest event.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
struct Counters {
    next: Offset,
    clock: u64,
}

/// One frame of a snapshot's file. The file contains the counters, then each topic's retention,
/// then every event in order of topic and offset, then the end.
#[derive(Debug, Serialize, Deserialize)]
enum Frame {
    Counters(Counters),
    Retention(TopicName, Retention),
    Record(TopicName, Offset, Stored),
    End,
}

/// A snapshot's file, open at its start, and its path.
#[derive(Debug)]
pub(crate) struct SnapshotFile {
    /// The file's path.
    pub(crate) path: PathBuf,
    /// The file.
    pub(crate) file: File,
}

/// The log's events in fjall, and its snapshots in files. All clones share the store.
#[derive(Clone)]
pub(crate) struct Machine {
    db: Database,
    state: Keyspace,
    /// The log's directory, which contains [`SNAPSHOTS`] and [`INCOMING`].
    dir: PathBuf,
    /// The generation of the keyspaces of events.
    generation: Arc<AtomicU64>,
    /// Locked for reading while the current generation's keyspaces are read outside `apply`, and
    /// for writing while an install changes the generation and drops the previous one.
    switch: Arc<RwLock<()>>,
    /// The offset of the next event, published once the events before it are durable.
    end: Arc<watch::Sender<Offset>>,
    /// The same offset, published for each topic that a receiver follows when an apply appends
    /// to the topic.
    ends: Arc<Mutex<BTreeMap<TopicName, watch::Sender<Offset>>>>,
    /// Locked while the newest snapshot is chosen, while its file is retired, or while it is
    /// opened.
    saving: Arc<Mutex<()>>,
}

impl Machine {
    /// Returns the state machine in `db`, with its snapshots under `dir`. Removes any partial
    /// snapshot that a crash left while it was being written, received or installed.
    pub(crate) fn open(db: Database, dir: &Path) -> io::Result<Machine> {
        let incoming = dir.join(INCOMING);
        if incoming.exists() {
            fs::remove_dir_all(&incoming)?;
        }
        fs::create_dir_all(&incoming)?;
        let snapshots = dir.join(SNAPSHOTS);
        fs::create_dir_all(&snapshots)?;
        for entry in fs::read_dir(&snapshots)? {
            let path = entry?.path();
            if path.to_string_lossy().ends_with(PARTIAL) {
                fs::remove_file(path)?;
            }
        }
        let state = db
            .keyspace("state", KeyspaceCreateOptions::default)
            .map_err(io::Error::other)?;
        let view = db.snapshot();
        let generation = generation_in(&view, &state)?;
        let next = counters_in(&view, &state)?.next;
        let machine = Machine {
            db,
            state,
            dir: dir.to_owned(),
            generation: Arc::new(AtomicU64::new(generation)),
            switch: Arc::default(),
            end: Arc::new(watch::channel(next).0),
            ends: Arc::default(),
            saving: Arc::default(),
        };
        machine.drop_generations(|other| other != generation)?;
        Ok(machine)
    }

    /// Returns a receiver of the offset of the next event, updated by each apply that appends to
    /// `topic`.
    pub(crate) fn follow(&self, topic: &TopicName) -> watch::Receiver<Offset> {
        let mut ends = self.ends.lock();
        let end = ends
            .entry(topic.clone())
            .or_insert_with(|| watch::channel(*self.end.borrow()).0);
        end.subscribe()
    }

    /// Publishes `next`, the offset of the next event, globally and to the followers of each
    /// topic in `appended`, or of every topic if it is `None`. Forgets each topic that no
    /// receiver follows.
    fn publish(&self, next: Offset, appended: Option<&BTreeSet<TopicName>>) {
        self.end.send_replace(next);
        let mut ends = self.ends.lock();
        ends.retain(|topic, end| {
            if appended.is_none_or(|appended| appended.contains(topic)) {
                end.send_replace(next);
            }
            end.receiver_count() > 0
        });
    }

    /// Returns `topic` as currently stored.
    pub(crate) fn cut(&self, topic: &TopicName) -> io::Result<Cut> {
        let _reading = self.reading();
        let view = self.db.snapshot();
        Ok(Cut {
            end: counters_in(&view, &self.state)?.next,
            events: self.existing(&self.name(EVENTS, topic))?,
            index: self.existing(&self.name(KEYS, topic))?,
            generation: self.generation.load(Ordering::SeqCst),
            machine: self.clone(),
            topic: topic.clone(),
            view,
        })
    }

    /// Returns the name of the keyspace of `kind` for `topic` in the current generation.
    fn name(&self, kind: &str, topic: &TopicName) -> String {
        named(self.generation.load(Ordering::SeqCst), kind, topic)
    }

    /// Returns a guard that keeps the current generation until it is dropped.
    fn reading(&self) -> RwLockReadGuard<'_, ()> {
        self.switch.read()
    }

    /// Returns the keyspace `name`, creating it if absent.
    fn keyspace(&self, name: &str) -> io::Result<Keyspace> {
        self.db
            .keyspace(name, KeyspaceCreateOptions::default)
            .map_err(io::Error::other)
    }

    /// Returns the keyspace `name`, or `None` if it does not exist.
    fn existing(&self, name: &str) -> io::Result<Option<Keyspace>> {
        if !self.db.keyspace_exists(name) {
            return Ok(None);
        }
        self.keyspace(name).map(Some)
    }

    /// Deletes the keyspaces of each generation for which `drop` returns true.
    fn drop_generations(&self, drop: impl Fn(u64) -> bool) -> io::Result<()> {
        for name in self.db.list_keyspace_names() {
            let generation = name
                .split_once('.')
                .and_then(|(generation, _)| generation.parse().ok());
            if generation.is_some_and(&drop) {
                let keyspace = self.keyspace(&name)?;
                self.db
                    .delete_keyspace(keyspace)
                    .map_err(io::Error::other)?;
            }
        }
        Ok(())
    }

    /// Returns the time of the oldest event of `topic`, or `None` if it has no events.
    pub(crate) fn oldest(&self, topic: &TopicName) -> io::Result<Option<u64>> {
        let _reading = self.reading();
        let Some(events) = self.existing(&self.name(EVENTS, topic))? else {
            return Ok(None);
        };
        let Some(item) = events.first_key_value() else {
            return Ok(None);
        };
        let value = item.value().map_err(io::Error::other)?;
        Ok(Some(decode::<Stored>(&value)?.time))
    }

    /// Returns the retention of each topic that does not keep every event.
    pub(crate) fn keeps(&self) -> io::Result<BTreeMap<TopicName, Retention>> {
        keeps_in(&self.db.snapshot(), &self.state)
    }

    /// Returns the newest event of `key` on `topic` and its offset, or `None` if the key has no
    /// events.
    fn newest(&self, topic: &TopicName, key: &str) -> io::Result<Option<(Offset, Stored)>> {
        let (Some(index), Some(events)) = (
            self.existing(&self.name(KEYS, topic))?,
            self.existing(&self.name(EVENTS, topic))?,
        ) else {
            return Ok(None);
        };
        let Some(offset) = index.get(index_key(key)).map_err(io::Error::other)? else {
            return Ok(None);
        };
        let offset = offset_of(&offset)?;
        Ok(Some((offset, stored_at(&events, offset)?)))
    }

    /// Applies `entries` in order, syncs the journal, and returns each responder with its
    /// entry's outcome.
    fn apply_all(&self, entries: Vec<EntryResponder<Types>>) -> io::Result<Answers> {
        let mut counters = counters_in(&self.db.snapshot(), &self.state)?;
        let mut answers = Vec::new();
        let mut appended = BTreeSet::new();
        for (entry, responder) in entries {
            let outcome = self.apply(entry, &mut counters, &mut appended)?;
            if let Some(responder) = responder {
                answers.push((responder, outcome));
            }
        }
        self.db
            .persist(PersistMode::SyncAll)
            .map_err(io::Error::other)?;
        self.publish(counters.next, Some(&appended));
        Ok(answers)
    }

    /// Applies `entry` and returns its outcome. Commits the entry's id and the resulting
    /// `counters` in the batch of its last effects, and adds each topic it appends to to
    /// `appended`.
    fn apply(
        &self,
        entry: Entry,
        counters: &mut Counters,
        appended: &mut BTreeSet<TopicName>,
    ) -> io::Result<Outcome> {
        let log_id = entry.log_id();
        let mut batch = self.db.batch();
        let outcome = match entry.payload {
            EntryPayload::Blank => Outcome::Applied,
            EntryPayload::Membership(membership) => {
                let stored = Membership::new(Some(log_id.clone()), membership);
                batch.insert(&self.state, MEMBERSHIP, encode(&stored));
                Outcome::Applied
            }
            EntryPayload::Normal(Command::Append { author, time, puts }) => {
                let topics: Vec<TopicName> = puts.iter().map(|put| put.topic.clone()).collect();
                let outcome = self.append(&mut batch, counters, &author, time, puts)?;
                if matches!(outcome, Outcome::Appended(_)) {
                    appended.extend(topics);
                }
                outcome
            }
            EntryPayload::Normal(Command::Retention { topic, keep }) => {
                if keep == Retention::Compact {
                    self.supersede(&topic)?;
                }
                match keep {
                    Retention::Forever => batch.remove(&self.state, keep_key(&topic)),
                    Retention::Compact | Retention::Period(_) => {
                        batch.insert(&self.state, keep_key(&topic), encode(&keep));
                    }
                }
                Outcome::Applied
            }
            EntryPayload::Normal(Command::Expire {
                topic,
                before,
                author,
                time,
            }) => {
                self.expire(counters, &topic, before, &author, time)?;
                appended.insert(topic);
                Outcome::Applied
            }
        };
        batch.insert(&self.state, APPLIED, encode(&log_id));
        batch.insert(&self.state, NEXT, encode(&counters.next));
        batch.insert(&self.state, CLOCK, encode(&counters.clock));
        batch.commit().map_err(io::Error::other)?;
        Ok(outcome)
    }

    /// Adds `puts` to `batch` at consecutive offsets starting from the next offset, stamped with
    /// `time`, or with the log's time if that is later. If a put's condition does not hold for
    /// the log as it was before the batch, adds nothing.
    ///
    /// In a compacted topic, the event a put supersedes is removed, and an event that a later put
    /// of the batch supersedes is not stored.
    fn append(
        &self,
        batch: &mut OwnedWriteBatch,
        counters: &mut Counters,
        author: &Principal,
        time: u64,
        puts: Vec<Put>,
    ) -> io::Result<Outcome> {
        for (index, put) in puts.iter().enumerate() {
            let Some(when) = put.when else { continue };
            let newest = self.newest(&put.topic, &put.key)?;
            let holds = match when {
                When::Absent => newest
                    .as_ref()
                    .is_none_or(|(_, stored)| stored.value.is_none()),
                When::At(offset) => newest.as_ref().is_some_and(|(at, _)| *at == offset),
            };
            if !holds {
                return Ok(Outcome::Conflict(Conflict {
                    index: u32::try_from(index).unwrap_or(u32::MAX),
                    newest: newest.map(|(offset, _)| offset),
                }));
            }
        }
        counters.clock = counters.clock.max(time);
        let first = counters.next;
        let mut events = Vec::with_capacity(puts.len());
        let mut newest = BTreeMap::new();
        for put in puts {
            let offset = counters.next;
            counters.next = offset.next();
            newest.insert((put.topic.clone(), put.key.clone()), offset);
            let stored = Stored {
                key: put.key,
                value: put.value,
                author: author.clone(),
                time: counters.clock,
            };
            events.push((put.topic, offset, stored));
        }
        let mut keeps = BTreeMap::new();
        for (topic, offset, stored) in events {
            let superseded = self.kept(&mut keeps, &topic)? == Retention::Compact
                && newest.get(&(topic.clone(), stored.key.clone())) != Some(&offset);
            if !superseded {
                let keyspace = self.keyspace(&self.name(EVENTS, &topic))?;
                batch.insert(&keyspace, to_key(offset), encode(&stored));
            }
        }
        for ((topic, key), offset) in newest {
            let index = self.keyspace(&self.name(KEYS, &topic))?;
            let previous = index.get(index_key(&key)).map_err(io::Error::other)?;
            if let Some(previous) = previous
                && self.kept(&mut keeps, &topic)? == Retention::Compact
            {
                batch.remove(&self.keyspace(&self.name(EVENTS, &topic))?, previous);
            }
            batch.insert(&index, index_key(&key), to_key(offset));
        }
        Ok(Outcome::Appended(first..counters.next))
    }

    /// Returns the retention of `topic`, caching it in `keeps` after the first read.
    fn kept(
        &self,
        keeps: &mut BTreeMap<TopicName, Retention>,
        topic: &TopicName,
    ) -> io::Result<Retention> {
        if let Some(keep) = keeps.get(topic) {
            return Ok(*keep);
        }
        let stored = read(&self.db.snapshot(), &self.state, &keep_key(topic))?;
        let keep = stored.unwrap_or(Retention::Forever);
        keeps.insert(topic.clone(), keep);
        Ok(keep)
    }

    /// Removes each event of `topic` that is not the newest event of its key.
    fn supersede(&self, topic: &TopicName) -> io::Result<()> {
        let (Some(index), Some(events)) = (
            self.existing(&self.name(KEYS, topic))?,
            self.existing(&self.name(EVENTS, topic))?,
        ) else {
            return Ok(());
        };
        let mut pass = Pass::new(&self.db);
        for item in events.iter() {
            let (key, value) = item.into_inner().map_err(io::Error::other)?;
            let name = decode::<Stored>(&value)?.key;
            if newest_in(&index, &name)? != Some(offset_of(&key)?) {
                pass.remove(&events, key.to_vec())?;
            }
        }
        pass.flush()
    }

    /// Removes the events of `topic` stamped before `before`, from the oldest up to the first
    /// stamped at or after it, since times increase with offsets. If a removed event is its key's
    /// newest and has a value, appends a removal of the key with `author` as its author, at the
    /// next offset, stamped with `time`, or with the log's time if that is later. If the removed
    /// event is the key's removal, the key has no events afterwards.
    ///
    /// Each batch of the pass commits the resulting `counters`, so a pass repeated after a crash
    /// appends each removal once, at the offset it would have had.
    fn expire(
        &self,
        counters: &mut Counters,
        topic: &TopicName,
        before: u64,
        author: &Principal,
        time: u64,
    ) -> io::Result<()> {
        let (Some(index), Some(events)) = (
            self.existing(&self.name(KEYS, topic))?,
            self.existing(&self.name(EVENTS, topic))?,
        ) else {
            return Ok(());
        };
        counters.clock = counters.clock.max(time);
        let mut pass = Pass::new(&self.db);
        for item in events.iter() {
            let (key, value) = item.into_inner().map_err(io::Error::other)?;
            let stored: Stored = decode(&value)?;
            if stored.time >= before {
                break;
            }
            pass.remove(&events, key.to_vec())?;
            if newest_in(&index, &stored.key)? != Some(offset_of(&key)?) {
                continue;
            }
            if stored.value.is_none() {
                pass.remove(&index, index_key(&stored.key))?;
                continue;
            }
            let offset = counters.next;
            counters.next = offset.next();
            let removal = Stored {
                key: stored.key,
                value: None,
                author: author.clone(),
                time: counters.clock,
            };
            pass.set(&index, index_key(&removal.key), to_key(offset).to_vec())?;
            pass.set(&self.state, NEXT.into(), encode(&counters.next))?;
            pass.set(&self.state, CLOCK.into(), encode(&counters.clock))?;
            pass.insert(&events, to_key(offset).to_vec(), encode(&removal))?;
        }
        pass.flush()
    }

    /// Returns the topics of `generation`.
    fn topics(&self, generation: u64) -> io::Result<BTreeSet<TopicName>> {
        let prefix = format!("{generation}.{EVENTS}.");
        self.db
            .list_keyspace_names()
            .iter()
            .filter_map(|name| name.strip_prefix(&prefix))
            .map(|topic| {
                topic
                    .parse()
                    .map_err(|_| invalid(format!("keyspace of topic `{topic}`")))
            })
            .collect()
    }

    /// Returns the metadata of a snapshot of `view`: the last applied entry and the membership.
    fn meta(&self, view: &impl Readable) -> io::Result<SnapshotMeta> {
        Ok(SnapshotMeta {
            last_log_id: read(view, &self.state, APPLIED)?,
            last_membership: read(view, &self.state, MEMBERSHIP)?.unwrap_or_default(),
        })
    }

    /// Writes the snapshot of `view`, whose events belong to `generation`, to a file, and makes it
    /// the newest snapshot unless a newer one exists.
    ///
    /// If an install has changed the generation since the view was taken, the installed
    /// snapshot covers more, so it is returned instead.
    fn build(&self, view: &fjall::Snapshot, generation: u64) -> io::Result<Snapshot> {
        let meta = self.meta(view)?;
        let snapshots = self.dir.join(SNAPSHOTS);
        let name = format!("{:032x}", minted());
        let partial = snapshots.join(format!("{name}{PARTIAL}"));
        let reading = self.reading();
        if self.generation.load(Ordering::SeqCst) != generation {
            drop(reading);
            let current = self.current()?;
            return current.ok_or_else(|| invalid(String::from("installed snapshot missing")));
        }
        let mut out = BufWriter::new(File::create(&partial)?);
        write_frame(&mut out, &Frame::Counters(counters_in(view, &self.state)?))?;
        for (topic, keep) in keeps_in(view, &self.state)? {
            write_frame(&mut out, &Frame::Retention(topic, keep))?;
        }
        for topic in self.topics(generation)? {
            let events = self.keyspace(&named(generation, EVENTS, &topic))?;
            for item in view.iter(&events) {
                let (key, value) = item.into_inner().map_err(io::Error::other)?;
                let event = Frame::Record(topic.clone(), offset_of(&key)?, decode(&value)?);
                write_frame(&mut out, &event)?;
            }
        }
        write_frame(&mut out, &Frame::End)?;
        out.into_inner()
            .map_err(io::IntoInnerError::into_error)?
            .sync_all()?;
        // `saving` is locked before `switch` whenever both are locked.
        drop(reading);
        let path = snapshots.join(&name);
        fs::rename(&partial, &path)?;
        File::open(&snapshots)?.sync_all()?;
        let file = File::open(&path)?;
        let _saving = self.saving.lock();
        let stored: Option<(SnapshotMeta, String)> =
            read(&self.db.snapshot(), &self.state, SNAPSHOT)?;
        if stored.is_some_and(|(stored, _)| stored.last_log_id > meta.last_log_id) {
            fs::remove_file(&path)?;
        } else {
            let mut batch = self.db.batch().durability(Some(PersistMode::SyncAll));
            batch.insert(&self.state, SNAPSHOT, encode(&(&meta, &name)));
            batch.commit().map_err(io::Error::other)?;
            self.retire(&name)?;
        }
        Ok(Snapshot {
            meta,
            snapshot: SnapshotFile { path, file },
        })
    }

    /// Replaces every event with those of `snapshot`, which covers `meta`, and makes it the
    /// newest snapshot.
    ///
    /// The events are written to the next generation in bounded batches, reading one event at a
    /// time. One batch of `state` then makes the generation, the snapshot's counters and its
    /// topics' retention current.
    fn install(&self, meta: &SnapshotMeta, snapshot: SnapshotFile) -> io::Result<()> {
        let generation = self.generation.load(Ordering::SeqCst) + 1;
        self.drop_generations(|other| other == generation)?;
        let mut input = BufReader::new(snapshot.file);
        let mut counters = Counters::default();
        let mut keeps = BTreeMap::new();
        let mut pass = Pass::new(&self.db);
        loop {
            match read_frame(&mut input)? {
                Frame::Counters(read) => counters = read,
                Frame::Retention(topic, keep) => {
                    keeps.insert(topic, keep);
                }
                Frame::Record(topic, offset, stored) => {
                    let index = self.keyspace(&named(generation, KEYS, &topic))?;
                    let key = index_key(&stored.key);
                    pass.set(&index, key, to_key(offset).to_vec())?;
                    let events = self.keyspace(&named(generation, EVENTS, &topic))?;
                    pass.insert(&events, to_key(offset).to_vec(), encode(&stored))?;
                }
                Frame::End => break,
            }
        }
        pass.flush()?;
        self.db
            .persist(PersistMode::SyncAll)
            .map_err(io::Error::other)?;
        let snapshots = self.dir.join(SNAPSHOTS);
        let name = format!("{:032x}", minted());
        fs::rename(&snapshot.path, snapshots.join(&name))?;
        File::open(&snapshots)?.sync_all()?;
        let _saving = self.saving.lock();
        let _switching = self.switch.write();
        let mut batch = self.db.batch().durability(Some(PersistMode::SyncAll));
        batch.insert(&self.state, GENERATION, generation.to_be_bytes());
        match &meta.last_log_id {
            Some(log_id) => batch.insert(&self.state, APPLIED, encode(log_id)),
            None => batch.remove(&self.state, APPLIED),
        }
        batch.insert(&self.state, MEMBERSHIP, encode(&meta.last_membership));
        batch.insert(&self.state, NEXT, encode(&counters.next));
        batch.insert(&self.state, CLOCK, encode(&counters.clock));
        for topic in self.keeps()?.keys() {
            if !keeps.contains_key(topic) {
                batch.remove(&self.state, keep_key(topic));
            }
        }
        for (topic, keep) in &keeps {
            batch.insert(&self.state, keep_key(topic), encode(keep));
        }
        batch.insert(&self.state, SNAPSHOT, encode(&(meta, &name)));
        batch.commit().map_err(io::Error::other)?;
        self.generation.store(generation, Ordering::SeqCst);
        self.publish(counters.next, None);
        self.drop_generations(|other| other != generation)?;
        self.retire(&name)
    }

    /// Returns the newest snapshot, with its file open.
    fn current(&self) -> io::Result<Option<Snapshot>> {
        let _saving = self.saving.lock();
        let stored: Option<(SnapshotMeta, String)> =
            read(&self.db.snapshot(), &self.state, SNAPSHOT)?;
        let Some((meta, name)) = stored else {
            return Ok(None);
        };
        let path = self.dir.join(SNAPSHOTS).join(name);
        let file = File::open(&path)?;
        Ok(Some(Snapshot {
            meta,
            snapshot: SnapshotFile { path, file },
        }))
    }

    /// Removes every snapshot file except `name` and those being written.
    fn retire(&self, name: &str) -> io::Result<()> {
        for entry in fs::read_dir(self.dir.join(SNAPSHOTS))? {
            let path = entry?.path();
            let file = path.file_name().map(|file| file.to_string_lossy());
            if file.is_some_and(|file| file != name && !file.ends_with(PARTIAL)) {
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }

    /// Appends `bytes`, which begin at `offset`, to the snapshot being received as `transfer`.
    pub(crate) fn receive(&self, transfer: u128, offset: u64, bytes: &[u8]) -> io::Result<()> {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.incoming(transfer))?;
        let held = file.metadata()?.len();
        if held != offset {
            return Err(invalid(format!(
                "chunk at {offset} of a snapshot of {held} bytes"
            )));
        }
        file.write_all(bytes)
    }

    /// Returns the snapshot received as `transfer`, after making it durable and checking that it
    /// is `length` bytes.
    pub(crate) fn received(&self, transfer: u128, length: u64) -> io::Result<SnapshotFile> {
        let path = self.incoming(transfer);
        let file = File::open(&path)?;
        file.sync_all()?;
        let held = file.metadata()?.len();
        if held != length {
            return Err(invalid(format!(
                "snapshot of {held} bytes, sent as {length}"
            )));
        }
        Ok(SnapshotFile { path, file })
    }

    /// Removes any remaining file of the snapshot received as `transfer`.
    pub(crate) fn discard(&self, transfer: u128) -> io::Result<()> {
        match fs::remove_file(self.incoming(transfer)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// Returns the path of the snapshot being received as `transfer`.
    fn incoming(&self, transfer: u128) -> PathBuf {
        self.dir.join(INCOMING).join(format!("{transfer:032x}"))
    }
}

impl RaftStateMachine<Types> for Machine {
    type SnapshotData = SnapshotFile;
    type SnapshotBuilder = Builder;

    async fn applied_state(&mut self) -> io::Result<(Option<LogId>, Membership)> {
        let meta = self.meta(&self.db.snapshot())?;
        Ok((meta.last_log_id, meta.last_membership))
    }

    async fn apply<S>(&mut self, entries: S) -> io::Result<()>
    where
        S: Stream<Item = io::Result<EntryResponder<Types>>> + Unpin + OptionalSend,
    {
        let entries: Vec<EntryResponder<Types>> = entries.try_collect().await?;
        let machine = self.clone();
        let answers = blocking(move || machine.apply_all(entries)).await?;
        for (responder, outcome) in answers {
            responder.send(outcome);
        }
        Ok(())
    }

    async fn get_snapshot_builder(&mut self) -> Builder {
        // `&mut self` excludes `apply`, so the view contains exactly what has been applied.
        Builder {
            machine: self.clone(),
            view: self.db.snapshot(),
            generation: self.generation.load(Ordering::SeqCst),
        }
    }

    async fn install_snapshot(
        &mut self,
        meta: &SnapshotMeta,
        snapshot: SnapshotFile,
    ) -> io::Result<()> {
        let machine = self.clone();
        let meta = meta.clone();
        blocking(move || machine.install(&meta, snapshot)).await
    }

    async fn get_current_snapshot(&mut self) -> io::Result<Option<Snapshot>> {
        let machine = self.clone();
        blocking(move || machine.current()).await
    }
}

/// Builds a snapshot from a view of a [`Machine`] taken when the builder was created.
pub(crate) struct Builder {
    machine: Machine,
    view: fjall::Snapshot,
    generation: u64,
}

impl RaftSnapshotBuilder<Types> for Builder {
    type SnapshotData = SnapshotFile;

    async fn build_snapshot(&mut self) -> io::Result<Snapshot> {
        let (machine, view, generation) =
            (self.machine.clone(), self.view.clone(), self.generation);
        blocking(move || machine.build(&view, generation)).await
    }
}

/// A topic as of one snapshot of the store: its events before [`Cut::end`], read a page at a
/// time.
pub(crate) struct Cut {
    machine: Machine,
    view: fjall::Snapshot,
    /// The generation of the snapshot.
    generation: u64,
    topic: TopicName,
    events: Option<Keyspace>,
    index: Option<Keyspace>,
    /// The offset of the log's next event; every event in the cut is before it.
    pub(crate) end: Offset,
}

/// The position where the next page of a [`Cut`] begins.
#[derive(Debug)]
pub(crate) enum Cursor {
    /// At the first event at or after this offset.
    From(Offset),
    /// At the event at the first of these ascending offsets; the rest are read in turn.
    Each(VecDeque<Offset>),
}

impl Cut {
    /// Returns the cursor over the newest event of each key, or of `key` only, at or after
    /// `from`.
    pub(crate) fn newest(&self, key: Option<&str>, from: Offset) -> io::Result<Cursor> {
        let _reading = self.current()?;
        let Some(index) = &self.index else {
            return Ok(Cursor::Each(VecDeque::new()));
        };
        let mut offsets = Vec::new();
        match key {
            Some(key) => {
                let newest = self.view.get(index, index_key(key));
                offsets.extend(newest.map_err(io::Error::other)?);
            }
            None => {
                for item in self.view.iter(index) {
                    offsets.push(item.value().map_err(io::Error::other)?);
                }
            }
        }
        let offsets = offsets.iter().map(|offset| offset_of(offset));
        let mut offsets: Vec<Offset> = offsets.collect::<io::Result<_>>()?;
        offsets.retain(|offset| *offset >= from);
        offsets.sort_unstable();
        Ok(Cursor::Each(offsets.into()))
    }

    /// Returns the next page of events at `cursor`, in order, and the cursor of the following
    /// page, or `None` once every event of the cut has been read. If `key` is given, only its
    /// events are included; if `newest` is set, only each key's newest event is included.
    ///
    /// # Errors
    ///
    /// The store's error, and [`io::ErrorKind::NotFound`] once an installed snapshot has replaced
    /// the store the cut was taken from.
    pub(crate) fn page(
        &self,
        cursor: Cursor,
        key: Option<&str>,
        newest: bool,
    ) -> io::Result<(Vec<Record>, Option<Cursor>)> {
        let _reading = self.current()?;
        let Some(events) = &self.events else {
            return Ok((Vec::new(), None));
        };
        let mut page = Vec::new();
        let mut bytes = 0;
        let mut full = |page: &Vec<Record>, read: usize| {
            bytes += read;
            page.len() >= PAGE_EVENTS || bytes >= PAGE_BYTES
        };
        match cursor {
            Cursor::Each(mut offsets) => {
                while let Some(offset) = offsets.pop_front() {
                    let stored = self.view.get(events, to_key(offset));
                    let Some(stored) = stored.map_err(io::Error::other)? else {
                        continue;
                    };
                    page.push(decode::<Stored>(&stored)?.event(&self.topic, offset));
                    if full(&page, stored.len()) && !offsets.is_empty() {
                        return Ok((page, Some(Cursor::Each(offsets))));
                    }
                }
            }
            Cursor::From(from) => {
                for item in self.view.range(events, to_key(from)..to_key(self.end)) {
                    let (at, stored) = item.into_inner().map_err(io::Error::other)?;
                    let offset = offset_of(&at)?;
                    let event: Stored = decode(&stored)?;
                    if key.is_none_or(|key| key == event.key)
                        && (!newest || self.is_newest(&event.key, offset)?)
                    {
                        page.push(event.event(&self.topic, offset));
                    }
                    if full(&page, stored.len()) {
                        return Ok((page, Some(Cursor::From(offset.next()))));
                    }
                }
            }
        }
        Ok((page, None))
    }

    /// Returns whether the newest event of `key` in the cut is at `offset`.
    fn is_newest(&self, key: &str, offset: Offset) -> io::Result<bool> {
        let Some(index) = &self.index else {
            return Ok(false);
        };
        let newest = self.view.get(index, index_key(key));
        Ok(newest.map_err(io::Error::other)?.as_deref() == Some(&to_key(offset)[..]))
    }

    /// Returns a guard that keeps the store the cut was taken from until it is dropped.
    fn current(&self) -> io::Result<RwLockReadGuard<'_, ()>> {
        let reading = self.machine.reading();
        if self.machine.generation.load(Ordering::SeqCst) != self.generation {
            let replaced = "a snapshot replaced the store";
            return Err(io::Error::new(io::ErrorKind::NotFound, replaced));
        }
        Ok(reading)
    }
}

/// Each entry's responder, and the outcome it sends.
type Answers = Vec<(ApplyResponder<Types>, Outcome)>;

/// The last value a pass writes at each key of a keyspace, by the keyspace's name and the key.
type Latest = BTreeMap<(String, Vec<u8>), (Keyspace, Vec<u8>)>;

/// Writes to the store in batches of at most [`BATCH`] bytes. A key written by [`Pass::set`]
/// gets the last value set in the batch.
struct Pass<'a> {
    db: &'a Database,
    batch: OwnedWriteBatch,
    latest: Latest,
    bytes: usize,
}

impl<'a> Pass<'a> {
    /// Returns an empty pass over `db`.
    fn new(db: &'a Database) -> Pass<'a> {
        Pass {
            db,
            batch: db.batch(),
            latest: BTreeMap::new(),
            bytes: 0,
        }
    }

    /// Writes `value` at `key` of `keyspace`, a key that the batch writes only once.
    fn insert(&mut self, keyspace: &Keyspace, key: Vec<u8>, value: Vec<u8>) -> io::Result<()> {
        self.bytes += key.len() + value.len();
        self.batch.insert(keyspace, key, value);
        self.bound()
    }

    /// Removes `key` of `keyspace`, a key that the batch writes only once.
    fn remove(&mut self, keyspace: &Keyspace, key: Vec<u8>) -> io::Result<()> {
        self.bytes += key.len();
        self.batch.remove(keyspace, key);
        self.bound()
    }

    /// Writes `value` at `key` of `keyspace`, replacing any value the batch already writes there.
    fn set(&mut self, keyspace: &Keyspace, key: Vec<u8>, value: Vec<u8>) -> io::Result<()> {
        self.bytes += key.len() + value.len();
        let name = keyspace.name().to_string();
        self.latest.insert((name, key), (keyspace.clone(), value));
        self.bound()
    }

    /// Commits the batch once it contains [`BATCH`] bytes.
    fn bound(&mut self) -> io::Result<()> {
        if self.bytes < BATCH {
            return Ok(());
        }
        self.flush()
    }

    /// Commits the batch.
    fn flush(&mut self) -> io::Result<()> {
        let mut batch = std::mem::replace(&mut self.batch, self.db.batch());
        for ((_, key), (keyspace, value)) in std::mem::take(&mut self.latest) {
            batch.insert(&keyspace, key, value);
        }
        self.bytes = 0;
        batch.commit().map_err(io::Error::other)
    }
}

/// Runs the blocking function `f` on the thread of the task that awaits it, and returns its
/// result. A multi-threaded runtime first moves the thread's other tasks to another worker
/// ([`tokio::task::block_in_place`]). A single-threaded runtime, such as a simulation's, runs `f`
/// in poll order, so its effects are ordered with every other task.
///
/// # Errors
///
/// The error returned by `f`.
pub(crate) async fn blocking<T>(f: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    use tokio::runtime::{Handle, RuntimeFlavor};

    match Handle::current().runtime_flavor() {
        RuntimeFlavor::MultiThread => tokio::task::block_in_place(f),
        _ => f(),
    }
}

/// Returns the name of the keyspace of `kind` for `topic` in `generation`.
fn named(generation: u64, kind: &str, topic: &TopicName) -> String {
    format!("{generation}.{kind}.{topic}")
}

/// Returns the key in `state` of the retention of `topic`.
fn keep_key(topic: &TopicName) -> String {
    format!("{KEEP}{topic}")
}

/// Returns the index key of `key`: a zero byte followed by `key`, since fjall rejects an empty
/// key.
fn index_key(key: &str) -> Vec<u8> {
    [&[0], key.as_bytes()].concat()
}

/// Returns the value at `key` of `keyspace` in `view`.
fn read<T: DeserializeOwned>(
    view: &impl Readable,
    keyspace: &Keyspace,
    key: &str,
) -> io::Result<Option<T>> {
    let bytes = view.get(keyspace, key).map_err(io::Error::other)?;
    bytes.map(|bytes| decode(&bytes)).transpose()
}

/// Returns the generation stored in `state` in `view`.
fn generation_in(view: &impl Readable, state: &Keyspace) -> io::Result<u64> {
    let Some(bytes) = view.get(state, GENERATION).map_err(io::Error::other)? else {
        return Ok(0);
    };
    let bytes = <[u8; 8]>::try_from(&*bytes)
        .map_err(|_| invalid(format!("generation of {} bytes", bytes.len())))?;
    Ok(u64::from_be_bytes(bytes))
}

/// Returns the counters stored in `state` in `view`.
fn counters_in(view: &impl Readable, state: &Keyspace) -> io::Result<Counters> {
    Ok(Counters {
        next: read(view, state, NEXT)?.unwrap_or_default(),
        clock: read(view, state, CLOCK)?.unwrap_or_default(),
    })
}

/// Returns the retention of each topic listed in `state` in `view`.
fn keeps_in(view: &impl Readable, state: &Keyspace) -> io::Result<BTreeMap<TopicName, Retention>> {
    let mut keeps = BTreeMap::new();
    for item in view.prefix(state, KEEP) {
        let (key, value) = item.into_inner().map_err(io::Error::other)?;
        let topic = std::str::from_utf8(&key[KEEP.len()..])
            .ok()
            .and_then(|topic| topic.parse().ok())
            .ok_or_else(|| invalid(String::from("key of a topic's keep")))?;
        keeps.insert(topic, decode(&value)?);
    }
    Ok(keeps)
}

/// Returns the offset of the newest event of `key` in `index`.
fn newest_in(index: &Keyspace, key: &str) -> io::Result<Option<Offset>> {
    let newest = index.get(index_key(key)).map_err(io::Error::other)?;
    newest.map(|newest| offset_of(&newest)).transpose()
}

/// Returns the event stored in `events` at `offset`.
fn stored_at(events: &Keyspace, offset: Offset) -> io::Result<Stored> {
    let bytes = events
        .get(to_key(offset))
        .map_err(io::Error::other)?
        .ok_or_else(|| {
            invalid(format!(
                "no event at offset {offset}, which the index names"
            ))
        })?;
    decode(&bytes)
}

/// Writes `frame` to `out`, prefixed by its length as four big-endian bytes.
fn write_frame(out: &mut impl Write, frame: &Frame) -> io::Result<()> {
    let bytes = encode(frame);
    let length = u32::try_from(bytes.len())
        .map_err(|_| invalid(format!("frame of {} bytes", bytes.len())))?;
    out.write_all(&length.to_be_bytes())?;
    out.write_all(&bytes)
}

/// Reads the next frame of `input`.
fn read_frame(input: &mut impl Read) -> io::Result<Frame> {
    let mut length = [0; 4];
    input.read_exact(&mut length)?;
    let mut bytes = vec![0; u32::from_be_bytes(length) as usize];
    input.read_exact(&mut bytes)?;
    decode(&bytes)
}

/// Returns the offset encoded in `bytes`.
fn offset_of(bytes: &[u8]) -> io::Result<Offset> {
    from_key(bytes).ok_or_else(|| invalid(format!("offset of {} bytes", bytes.len())))
}

/// Returns the error for stored data that does not match what the store writes.
fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use schema::{Name, Placement};

    use super::*;
    use crate::consensus::Member;

    /// The topic the tests append to.
    const NOTES: TopicName = TopicName::from_static("test:notes@1");

    /// Returns the machine of a new store, and the directory that contains it.
    fn machine() -> (Machine, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("a directory");
        let db = Database::builder(dir.path().join("store")).open();
        let machine = Machine::open(db.expect("a store"), dir.path());
        (machine.expect("a machine"), dir)
    }

    /// Applies `commands` to `machine` as its first entries.
    fn apply(machine: &Machine, commands: impl IntoIterator<Item = Command>) {
        let member = || Member {
            host: String::from("cloud"),
            store: 0,
        };
        let entries = commands.into_iter().zip(1..).map(|(command, index)| {
            let id = openraft::testing::log_id::<Types>(1, member(), index);
            (Entry::new(id, EntryPayload::Normal(command)), None)
        });
        machine.apply_all(entries.collect()).expect("applied");
    }

    /// Returns an append of one event for each of `keys`, with the key as its value, stamped
    /// `time`.
    fn append(time: u64, keys: &[&str]) -> Command {
        let put = |key: &&str| Put {
            topic: NOTES,
            key: (*key).to_owned(),
            value: Some(key.as_bytes().to_vec()),
            when: None,
        };
        Command::Append {
            author: Principal::Operator,
            time,
            puts: keys.iter().map(put).collect(),
        }
    }

    /// Returns each event of the topic stored in `machine`, starting at `from`.
    fn held(machine: &Machine, from: u64) -> Vec<Record> {
        let cut = machine.cut(&NOTES).expect("a cut");
        let page = cut.page(Cursor::From(Offset::from(from)), None, false);
        let (events, next) = page.expect("a page");
        assert!(next.is_none());
        events
    }

    /// Returns the event of the topic at `offset` for `key`, with the key as its value if
    /// `valued` and no value otherwise, by `author` at `time`.
    fn event(offset: u64, key: &str, valued: bool, author: &Principal, time: u64) -> Record {
        Record {
            topic: NOTES,
            offset: Offset::from(offset),
            key: key.to_owned(),
            value: valued.then(|| key.as_bytes().to_vec()),
            author: author.clone(),
            time,
        }
    }

    #[test]
    fn compaction_keeps_the_newest_event_of_every_key_the_empty_key_included() {
        let (machine, _dir) = machine();
        let compact = Command::Retention {
            topic: NOTES,
            keep: Retention::Compact,
        };
        apply(
            &machine,
            [append(1, &["a", "", "a"]), compact, append(2, &[""])],
        );
        let operator = Principal::Operator;
        let newest = [
            event(2, "a", true, &operator, 1),
            event(3, "", true, &operator, 2),
        ];
        assert_eq!(held(&machine, 0), newest);
    }

    #[test]
    fn expiring_a_keys_newest_event_appends_its_removal() {
        let (machine, _dir) = machine();
        let log = Principal::Component(Placement {
            component: Name::from_static("log"),
            host: Name::from_static("cloud"),
        });
        let expire = |before, time| Command::Expire {
            topic: NOTES,
            before,
            author: log.clone(),
            time,
        };
        apply(
            &machine,
            [append(1, &["a"]), append(5, &["b"]), expire(3, 9)],
        );
        let kept = event(1, "b", true, &Principal::Operator, 5);
        assert_eq!(held(&machine, 0), [kept, event(2, "a", false, &log, 9)]);
    }

    #[test]
    fn a_removal_expires_with_nothing_appended() {
        let (machine, _dir) = machine();
        let expire = |before, time| Command::Expire {
            topic: NOTES,
            before,
            author: Principal::Operator,
            time,
        };
        apply(&machine, [append(1, &["a"]), expire(3, 9), expire(12, 20)]);
        assert_eq!(held(&machine, 0), []);
        assert_eq!(machine.cut(&NOTES).expect("a cut").end, Offset::from(2));
    }
}
