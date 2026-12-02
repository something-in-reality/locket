//! [`Store`]: the log's records in fjall. One keyspace per topic holds its records, keyed by the
//! big-endian offset; a meta keyspace holds the log's id and the store's [`Mode`]. One writer
//! thread assigns offsets from one counter, stamps each record's time, holds each conditional
//! append to its topic's newest record, ingests a leader's records at their own offsets, changes
//! the mode, and writes each group of queued writes in one batch, synced once. A failed commit
//! stops the writer thread: fjall refuses every write after one.

use std::collections::HashMap;
use std::ops::Bound;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use fjall::{Database, Keyspace, KeyspaceCreateOptions, PersistMode};
use identity::{EndpointId, Format};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot, watch};
use tracing::error;

use crate::MAX_TOPIC;
use crate::error::{Error, Result};
use crate::offset::Offset;
use crate::protocol::Answer;
use crate::record::Record;

/// The keyspace that holds the log's id.
const META: &str = "meta";

/// The key of the log's id in [`META`].
const ID: &[u8] = b"id";

/// The key in [`META`] of a replica: a store that ingests a leader's records and takes no append.
const REPLICA: &[u8] = b"replica";

/// The key in [`META`] of a log that has ended on this store, and the offset it ended at: its
/// records continue on the follower it was handed to.
const ENDED: &[u8] = b"ended";

/// The prefix of a topic's keyspace name.
const TOPIC: &str = "topic.";

/// fjall names a keyspace in at most 255 bytes, and a topic's keyspace name is [`TOPIC`] and the
/// topic.
const _: () = assert!(TOPIC.len() + MAX_TOPIC == 255);

/// How many appends wait for the writer thread.
const QUEUE: usize = 1024;

/// The most appends one batch writes.
const GROUP: usize = 256;

/// The most records one read returns.
pub(crate) const READ: usize = 256;

/// A record as its keyspace holds it beside its offset, the key: the log's time when it was
/// appended, its author, and its payload.
#[derive(Serialize, Deserialize)]
struct Entry {
    time: Timestamp,
    author: EndpointId,
    payload: Vec<u8>,
}

impl Format for Entry {
    const NAME: &'static str = "a stored record";
}

/// What a store takes: appends while it leads, a leader's records while it is a replica, and
/// neither once its log has ended on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The store leads: it takes appends and assigns their offsets.
    Leader,
    /// The store follows a leader: it ingests the leader's records at their offsets.
    Replica,
    /// The log ended on this store at this offset, its end, and continues on its follower.
    Ended(Offset),
}

/// An append waiting for the writer thread: its topic's keyspace, its author and payload, the
/// offset at or after which its topic must hold no record when it is conditional, and where it is
/// answered.
struct Append {
    keyspace: Keyspace,
    author: EndpointId,
    payload: Vec<u8>,
    end: Option<Offset>,
    stored: oneshot::Sender<Result<Answer>>,
}

/// A leader's record waiting for the writer thread: its topic's keyspace, the record, and where
/// its storing is answered.
struct Ingest {
    keyspace: Keyspace,
    record: Record<Vec<u8>>,
    stored: oneshot::Sender<Result<()>>,
}

/// What the writer thread takes, in order.
enum Write {
    /// An append, stored while the store leads.
    Append(Append),
    /// A leader's record, stored at its offset while the store is a replica.
    Ingest(Ingest),
    /// A change of the store's mode, stored with the writes queued before it, answered with the
    /// store's end.
    Mode(Change, oneshot::Sender<Result<Offset>>),
}

/// A change of a store's [`Mode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    /// A leader ends the log at its end: it takes no append after.
    End,
    /// A replica takes the lead once it holds every record below `end`, the offset its leader
    /// ended at; a leader at that end stays one.
    Lead(Offset),
    /// An ended log becomes a replica of the log's next leader.
    Follow,
}

/// A topic's newest record, as the writer thread holds it: its offset, author and payload.
type Newest = Option<(Offset, EndpointId, Vec<u8>)>;

/// The log's records: the database of every topic's keyspace, its meta keyspace, the log's id,
/// the log's end, the store's mode, and the queue to the writer thread.
#[derive(Clone)]
pub(crate) struct Store {
    db: Database,
    meta: Keyspace,
    id: Arc<Mutex<u128>>,
    end: watch::Receiver<Offset>,
    mode: watch::Receiver<Mode>,
    writes: mpsc::Sender<Write>,
}

impl Store {
    /// Returns whether `dir` holds a store: it exists and is not empty.
    pub(crate) fn exists(dir: &Path) -> bool {
        std::fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_some())
    }

    /// Creates the store in `dir` as a replica with a new id, unless a store is there.
    pub(crate) fn create_replica(dir: &Path) -> Result<()> {
        if Store::exists(dir) {
            return Ok(());
        }
        let db = Database::builder(dir).open()?;
        let meta = db.keyspace(META, KeyspaceCreateOptions::default)?;
        let mut batch = db.batch().durability(Some(PersistMode::SyncAll));
        batch.insert(&meta, ID, minted());
        batch.insert(&meta, REPLICA, []);
        batch.commit()?;
        Ok(())
    }

    /// Opens the store in `dir`, creating it as a leader with a new id when absent, and starts
    /// the writer thread after the newest record of any topic the store holds, in the mode its
    /// meta keyspace holds.
    pub(crate) fn open(dir: &Path) -> Result<Store> {
        let db = Database::builder(dir).open()?;
        let meta = db.keyspace(META, KeyspaceCreateOptions::default)?;
        let id = id(&db, &meta)?;
        let mode = mode(&meta)?;
        let stored = db
            .list_keyspace_names()
            .iter()
            .filter(|name| name.starts_with(TOPIC))
            .map(|name| db.keyspace(name, KeyspaceCreateOptions::default))
            .collect::<fjall::Result<Vec<_>>>()?;
        let (next, clock) = newest(&stored)?.map_or(
            (Offset::default(), Timestamp::UNIX_EPOCH),
            |(offset, time)| (offset.next(), time),
        );
        let (end, watched) = watch::channel(next);
        let (modes, mode) = watch::channel(mode);
        let (writes, queued) = mpsc::channel(QUEUE);
        let writer = Writer {
            db: db.clone(),
            meta: meta.clone(),
            end,
            mode: modes,
            next,
            clock,
            topics: HashMap::new(),
        };
        thread::Builder::new()
            .name("belmont-log-writer".to_owned())
            .spawn(move || writer.run(queued))
            .expect("the operating system starts the writer thread");
        Ok(Store {
            db,
            meta,
            id: Arc::new(Mutex::new(id)),
            end: watched,
            mode,
            writes,
        })
    }

    /// Returns the log's id, minted when the store was created or adopted from its leader.
    pub(crate) fn id(&self) -> u128 {
        *self.id.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes `id`, the leader's, as the log's id: a store that holds no record adopts it, and
    /// one that holds records must hold that log.
    ///
    /// # Errors
    ///
    /// [`Error::Layout`] when the store holds records of another log, and [`Error::Store`] when
    /// the id fails to store.
    pub(crate) fn adopt(&self, id: u128) -> Result<()> {
        let mut held = self.id.lock().unwrap_or_else(PoisonError::into_inner);
        if *held == id {
            return Ok(());
        }
        if *self.end.borrow() != Offset::default() {
            return Err(Error::Layout {
                expected: "the records of the log it follows",
                found: format!("the records of another log, {:032x}", *held),
            });
        }
        self.meta.insert(ID, id.to_be_bytes())?;
        self.db.persist(PersistMode::SyncAll)?;
        *held = id;
        Ok(())
    }

    /// Returns the store's mode, which changes as the writer thread stores each change.
    pub(crate) fn mode(&self) -> watch::Receiver<Mode> {
        self.mode.clone()
    }

    /// Returns the log's end: the offset the next append takes, which advances as each batch is
    /// stored.
    pub(crate) fn end(&self) -> watch::Receiver<Offset> {
        self.end.clone()
    }

    /// Returns the keyspace of `topic`'s records, created when absent. Only an authorized writer
    /// and a follower ingesting its leader's records call it, so only a stored record creates
    /// storage.
    pub(crate) fn keyspace(&self, topic: &str) -> Result<Keyspace> {
        Ok(self
            .db
            .keyspace(&format!("{TOPIC}{topic}"), KeyspaceCreateOptions::default)?)
    }

    /// Completes once the writer thread has stopped, after a failed commit.
    pub(crate) async fn closed(&self) {
        self.writes.closed().await;
    }

    /// Queues `write` for the writer thread.
    async fn queue(&self, write: Write) -> Result<()> {
        self.writes
            .send(write)
            .await
            .map_err(|_| Error::from(fjall::Error::Poisoned))
    }

    /// Queues `record`, a leader's, to be stored in `keyspace` at its own offset, with its own
    /// time and author, and returns the future of its storing. The store must be a replica whose
    /// end is the record's offset.
    ///
    /// # Errors
    ///
    /// From the future: [`Error::Unwritable`] when the store is no replica or the record is not
    /// the next, and [`Error::Store`] as for [`Store::submit`].
    pub(crate) async fn ingest(
        &self,
        keyspace: &Keyspace,
        record: Record<Vec<u8>>,
    ) -> Result<impl Future<Output = Result<()>> + use<>> {
        let (stored, answer) = oneshot::channel();
        let ingest = Ingest {
            keyspace: keyspace.clone(),
            record,
            stored,
        };
        self.queue(Write::Ingest(ingest)).await?;
        Ok(async move {
            answer
                .await
                .unwrap_or_else(|_| Err(Error::from(fjall::Error::Poisoned)))
        })
    }

    /// Stores `change` after every write queued before it, and returns the store's end.
    async fn change(&self, change: Change) -> Result<Offset> {
        let (changed, answer) = oneshot::channel();
        self.queue(Write::Mode(change, changed)).await?;
        answer
            .await
            .unwrap_or_else(|_| Err(Error::from(fjall::Error::Poisoned)))
    }

    /// Ends the log on this store, a leader, at its end, which it returns: every append stored
    /// before is in the log, and every append after is refused. The end is stored in the batch
    /// that stops the appends; ending an ended log returns its end.
    ///
    /// # Errors
    ///
    /// [`Error::Unwritable`] when the store is a replica, and [`Error::Store`] when the change
    /// fails to store.
    pub(crate) async fn end_log(&self) -> Result<Offset> {
        self.change(Change::End).await
    }

    /// Makes this store, a replica holding every record below `end`, the log's leader; a leader
    /// at `end` stays one, so a leader's end marker delivered again is taken again.
    ///
    /// # Errors
    ///
    /// [`Error::Unwritable`] when the store's end is another, or its log has ended, and
    /// [`Error::Store`] when the change fails to store.
    pub(crate) async fn lead(&self, end: Offset) -> Result<()> {
        self.change(Change::Lead(end)).await.map(drop)
    }

    /// Makes this store, whose log ended on it, a replica of the log's next leader; a replica
    /// stays one.
    ///
    /// # Errors
    ///
    /// [`Error::Unwritable`] when the store leads, and [`Error::Store`] when the change fails to
    /// store.
    pub(crate) async fn follow(&self) -> Result<()> {
        self.change(Change::Follow).await.map(drop)
    }

    /// Returns up to [`READ`] records of every topic from `from`, in offset order, below `end`,
    /// each with its topic. The log's offsets are dense, so the records below `from` plus
    /// [`READ`] are at most that many.
    pub(crate) async fn read_all(
        &self,
        from: Offset,
        end: Offset,
    ) -> Result<Vec<(String, Record<Vec<u8>>)>> {
        let bound = Offset::from(u64::from(from).saturating_add(READ as u64)).min(end);
        if bound <= from {
            return Ok(Vec::new());
        }
        let keyspaces = self
            .db
            .list_keyspace_names()
            .iter()
            .filter_map(|name| name.strip_prefix(TOPIC).map(str::to_owned))
            .map(|topic| Ok((topic.clone(), self.keyspace(&topic)?)))
            .collect::<Result<Vec<_>>>()?;
        let keys = from.to_key()..bound.to_key();
        tokio::task::spawn_blocking(move || {
            let mut records = Vec::new();
            for (topic, keyspace) in keyspaces {
                for guard in keyspace.range(keys.clone()) {
                    let (key, value) = guard.into_inner()?;
                    records.push((topic.clone(), record(&key, &value)?));
                }
            }
            records.sort_by_key(|(_, record)| record.offset);
            Ok(records)
        })
        .await
        .unwrap_or_else(|error| std::panic::resume_unwind(error.into_panic()))
    }

    /// Queues `payload` to be stored in `keyspace` as `author`'s, and returns the future of its
    /// answer: its offset once it is synced. Appends queued one after another are stored in that
    /// order, and those the writer thread finds queued together are committed as one batch.
    ///
    /// With `end`, the append is conditional: when the topic holds a record at or after `end`,
    /// nothing is stored and the answer is [`Answer::Conflict`] with the newest record's offset,
    /// unless that record is this author's with this payload, an append delivered again, which is
    /// answered with its offset.
    ///
    /// # Errors
    ///
    /// When queueing and from the future: [`Error::Store`] when its batch fails to commit or the
    /// topic's newest record fails to read, or as fjall's `Poisoned` once the writer thread has
    /// stopped after an earlier failure.
    pub(crate) async fn submit(
        &self,
        keyspace: &Keyspace,
        author: EndpointId,
        payload: Vec<u8>,
        end: Option<Offset>,
    ) -> Result<impl Future<Output = Result<Answer>> + use<>> {
        let (stored, answer) = oneshot::channel();
        let append = Append {
            keyspace: keyspace.clone(),
            author,
            payload,
            end,
            stored,
        };
        self.queue(Write::Append(append)).await?;
        Ok(async move {
            answer
                .await
                .unwrap_or_else(|_| Err(Error::from(fjall::Error::Poisoned)))
        })
    }

    /// Returns up to [`READ`] of `topic`'s records from `from`, in order, below `end` when one is
    /// given. An end at or below `from` gives an empty range, and a topic without a keyspace,
    /// which nobody has written, holds no records.
    pub(crate) async fn read(
        &self,
        topic: &str,
        from: Offset,
        end: Option<Offset>,
    ) -> Result<Vec<Record<Vec<u8>>>> {
        let name = format!("{TOPIC}{topic}");
        if !self.db.keyspace_exists(&name) {
            return Ok(Vec::new());
        }
        let keyspace = self.db.keyspace(&name, KeyspaceCreateOptions::default)?;
        let keys = (
            Bound::Included(from.to_key()),
            end.map_or(Bound::Unbounded, |end| {
                Bound::Excluded(end.max(from).to_key())
            }),
        );
        tokio::task::spawn_blocking(move || {
            keyspace
                .range(keys)
                .take(READ)
                .map(|guard| {
                    let (key, value) = guard.into_inner()?;
                    record(&key, &value)
                })
                .collect()
        })
        .await
        .unwrap_or_else(|error| std::panic::resume_unwind(error.into_panic()))
    }
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("id", &self.id)
            .field("end", &*self.end.borrow())
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Append {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Append")
            .field("author", &self.author)
            .field("payload", &self.payload.len())
            .finish_non_exhaustive()
    }
}

/// Returns a new log id's bytes, from the operating system's random source.
fn minted() -> [u8; 16] {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).expect("the operating system's random source fills 16 bytes");
    bytes
}

/// Returns the log's id from `meta`, `db`'s meta keyspace, minting and storing one when absent.
fn id(db: &Database, meta: &Keyspace) -> Result<u128> {
    if let Some(bytes) = meta.get(ID)? {
        let bytes: [u8; 16] = bytes.as_ref().try_into().map_err(|_| Error::Layout {
            expected: "a 16-byte log id",
            found: format!("{} bytes", bytes.len()),
        })?;
        return Ok(u128::from_be_bytes(bytes));
    }
    let bytes = minted();
    meta.insert(ID, bytes)?;
    db.persist(PersistMode::SyncAll)?;
    Ok(u128::from_be_bytes(bytes))
}

/// Returns the store's mode from `meta`: ended at the offset [`ENDED`] holds, a replica while it
/// holds [`REPLICA`], and otherwise the leader.
fn mode(meta: &Keyspace) -> Result<Mode> {
    if let Some(bytes) = meta.get(ENDED)? {
        let offset = Offset::from_key(&bytes).ok_or_else(|| Error::Layout {
            expected: "an 8-byte offset as the end",
            found: format!("{} bytes", bytes.len()),
        })?;
        return Ok(Mode::Ended(offset));
    }
    Ok(if meta.contains_key(REPLICA)? {
        Mode::Replica
    } else {
        Mode::Leader
    })
}

/// Returns the newest stored record's offset and time, across `keyspaces`.
fn newest<'a>(
    keyspaces: impl IntoIterator<Item = &'a Keyspace>,
) -> Result<Option<(Offset, Timestamp)>> {
    let mut newest = None;
    for keyspace in keyspaces {
        if let Some(guard) = keyspace.last_key_value() {
            let (key, value) = guard.into_inner()?;
            let record = record(&key, &value)?;
            if newest.is_none_or(|(offset, _)| record.offset > offset) {
                newest = Some((record.offset, record.time));
            }
        }
    }
    Ok(newest)
}

/// Returns the record a keyspace holds at `key`.
fn record(key: &[u8], value: &[u8]) -> Result<Record<Vec<u8>>> {
    let offset = Offset::from_key(key).ok_or_else(|| Error::Layout {
        expected: "an 8-byte offset as a key",
        found: format!("{} bytes", key.len()),
    })?;
    let Entry {
        time,
        author,
        payload,
    } = Entry::decode(value).map_err(|source| Error::Entry { offset, source })?;
    Ok(Record {
        offset,
        time,
        author,
        payload,
    })
}

/// Returns the newest record of `keyspace`: the one `held` holds by its name, else the newest it
/// stores, which then joins `held`.
fn newest_in<'a>(held: &'a mut HashMap<String, Newest>, keyspace: &Keyspace) -> Result<&'a Newest> {
    let name: &str = keyspace.name();
    if !held.contains_key(name) {
        let stored = keyspace
            .last_key_value()
            .map(|guard| {
                let (key, value) = guard.into_inner()?;
                let record = record(&key, &value)?;
                Ok::<_, Error>((record.offset, record.author, record.payload))
            })
            .transpose()?;
        held.insert(name.to_owned(), stored);
    }
    Ok(&held[name])
}

/// Returns what a conditional append whose topic holds `newest` is answered without a write: a
/// conflict when the topic holds a record at or after `end`, or the offset of that record when it
/// is `author`'s `payload`, delivered again. `None` when the append is stored.
fn conditional(newest: &Newest, end: Offset, author: EndpointId, payload: &[u8]) -> Option<Answer> {
    let (offset, newest_author, newest_payload) = newest.as_ref()?;
    (*offset >= end).then(|| {
        if *newest_author == author && newest_payload == payload {
            Answer::Appended(*offset)
        } else {
            Answer::Conflict(*offset)
        }
    })
}

/// The writer thread's state: the database and its meta keyspace, the log's end and the store's
/// mode it publishes, the offset the next record takes, the log's clock, and each topic's newest
/// record it has read.
struct Writer {
    db: Database,
    meta: Keyspace,
    end: watch::Sender<Offset>,
    mode: watch::Sender<Mode>,
    next: Offset,
    clock: Timestamp,
    topics: HashMap<String, Newest>,
}

/// Where a write in a batch is answered once the batch commits.
enum Answered {
    /// An append, stored at this offset.
    Append(oneshot::Sender<Result<Answer>>, Offset),
    /// An ingested record.
    Ingest(oneshot::Sender<Result<()>>),
    /// A change of mode, answered with the end.
    Mode(oneshot::Sender<Result<Offset>>),
}

impl Writer {
    /// Writes each group of queued writes in one batch, synced once, moves the log's end past
    /// the batch and publishes the mode it leaves, and answers each write: an append with its
    /// offset, or, for a conditional append its topic has moved past, as [`conditional`] answers
    /// it; a write the mode refuses with [`Error::Unwritable`].
    ///
    /// A failed commit answers its writes with the failure and ends the thread: fjall poisons
    /// its database when a commit fails, and refuses every write after. The thread also ends
    /// when every queue sender is dropped.
    fn run(mut self, mut queued: mpsc::Receiver<Write>) {
        while let Some(first) = queued.blocking_recv() {
            let mut group = vec![first];
            while group.len() < GROUP
                && let Ok(write) = queued.try_recv()
            {
                group.push(write);
            }
            let mut batch = self.db.batch().durability(Some(PersistMode::SyncAll));
            let mut mode = *self.mode.borrow();
            let mut answers = Vec::with_capacity(group.len());
            for write in group {
                match write {
                    Write::Append(append) => {
                        if let Some(answered) = self.append(&mut batch, mode, append) {
                            answers.push(answered);
                        }
                    }
                    Write::Ingest(ingest) => {
                        if let Some(answered) = self.ingest(&mut batch, mode, ingest) {
                            answers.push(answered);
                        }
                    }
                    Write::Mode(change, changed) => match self.change(&mut batch, mode, change) {
                        Ok(changed_to) => {
                            mode = changed_to;
                            answers.push(Answered::Mode(changed));
                        }
                        Err(error) => drop(changed.send(Err(error))),
                    },
                }
            }
            if let Err(error) = batch.commit() {
                error!(%error, "committing a batch; the store stops writing");
                let error = Arc::new(error);
                for answered in answers {
                    let failed = || Error::Store(error.clone());
                    match answered {
                        Answered::Append(stored, _) => drop(stored.send(Err(failed()))),
                        Answered::Ingest(stored) => drop(stored.send(Err(failed()))),
                        Answered::Mode(changed) => drop(changed.send(Err(failed()))),
                    }
                }
                return;
            }
            self.end.send_replace(self.next);
            self.mode.send_replace(mode);
            for answered in answers {
                match answered {
                    Answered::Append(stored, offset) => {
                        drop(stored.send(Ok(Answer::Appended(offset))));
                    }
                    Answered::Ingest(stored) => drop(stored.send(Ok(()))),
                    Answered::Mode(changed) => drop(changed.send(Ok(self.next))),
                }
            }
        }
    }

    /// Adds `append` to `batch` while the store, in `mode`, leads, and returns where it is
    /// answered once the batch commits; answers it at once when it is refused or conditional on
    /// a topic that has moved past it.
    fn append(
        &mut self,
        batch: &mut fjall::OwnedWriteBatch,
        mode: Mode,
        append: Append,
    ) -> Option<Answered> {
        if mode != Mode::Leader {
            let reason = format!("the store takes no append as {mode:?}");
            append.stored.send(Err(Error::Unwritable { reason })).ok();
            return None;
        }
        if let Some(end) = append.end {
            let answer = match newest_in(&mut self.topics, &append.keyspace) {
                Ok(newest) => conditional(newest, end, append.author, &append.payload).map(Ok),
                Err(error) => Some(Err(error)),
            };
            if let Some(answer) = answer {
                append.stored.send(answer).ok();
                return None;
            }
        }
        self.clock = self.clock.max(Timestamp::now());
        let record = Record {
            offset: self.next,
            time: self.clock,
            author: append.author,
            payload: append.payload,
        };
        let offset = self.insert(batch, &append.keyspace, record);
        Some(Answered::Append(append.stored, offset))
    }

    /// Adds `ingest`'s record to `batch` at its own offset while the store, in `mode`, is a
    /// replica whose end is that offset, and returns where it is answered once the batch commits;
    /// answers it at once when it is refused.
    fn ingest(
        &mut self,
        batch: &mut fjall::OwnedWriteBatch,
        mode: Mode,
        ingest: Ingest,
    ) -> Option<Answered> {
        let offset = ingest.record.offset;
        let refusal = match mode {
            Mode::Replica if offset == self.next => None,
            Mode::Replica => Some(format!(
                "the replica's next record is at offset {}, not {offset}",
                self.next
            )),
            mode => Some(format!("the store ingests no record as {mode:?}")),
        };
        if let Some(reason) = refusal {
            ingest.stored.send(Err(Error::Unwritable { reason })).ok();
            return None;
        }
        self.clock = self.clock.max(ingest.record.time);
        self.insert(batch, &ingest.keyspace, ingest.record);
        Some(Answered::Ingest(ingest.stored))
    }

    /// Adds `record` to `batch` in `keyspace` at its offset, holds it as its topic's newest, and
    /// moves the next offset past it, which it returns.
    fn insert(
        &mut self,
        batch: &mut fjall::OwnedWriteBatch,
        keyspace: &Keyspace,
        record: Record<Vec<u8>>,
    ) -> Offset {
        let entry = Entry {
            time: record.time,
            author: record.author,
            payload: record.payload,
        };
        batch.insert(keyspace, record.offset.to_key(), entry.encode());
        let name: &str = keyspace.name();
        let newest = Some((record.offset, entry.author, entry.payload));
        self.topics.insert(name.to_owned(), newest);
        self.next = record.offset.next();
        record.offset
    }

    /// Adds `change` of the store, in `mode`, to `batch`, and returns the mode it leaves.
    fn change(
        &self,
        batch: &mut fjall::OwnedWriteBatch,
        mode: Mode,
        change: Change,
    ) -> Result<Mode> {
        let refused = || {
            let reason = format!("the store takes no {change:?} as {mode:?}");
            Err(Error::Unwritable { reason })
        };
        match (change, mode) {
            (Change::End, Mode::Leader) => {
                batch.insert(&self.meta, ENDED, self.next.to_key());
                Ok(Mode::Ended(self.next))
            }
            (Change::End, Mode::Ended(end)) => Ok(Mode::Ended(end)),
            (Change::Lead(end), Mode::Replica | Mode::Leader) if end == self.next => {
                batch.remove(&self.meta, REPLICA);
                Ok(Mode::Leader)
            }
            (Change::Follow, Mode::Ended(_) | Mode::Replica) => {
                batch.remove(&self.meta, ENDED);
                batch.insert(&self.meta, REPLICA, []);
                Ok(Mode::Replica)
            }
            _ => refused(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A conditional append is stored while its topic holds no record at or after its end; past it,
    // it is a conflict naming the newest record, unless that record is its own, delivered again.
    #[test]
    fn conditional_append_is_held_to_the_topics_newest_record() {
        let (author, other) = (
            identity::SecretKey::from_bytes(&[2; 32]).public(),
            identity::SecretKey::from_bytes(&[3; 32]).public(),
        );
        let newest: Newest = Some((Offset::from(7), author, b"mine".to_vec()));
        assert_eq!(conditional(&None, Offset::from(0), author, b"mine"), None);
        assert_eq!(conditional(&newest, Offset::from(8), author, b"mine"), None);
        assert_eq!(
            conditional(&newest, Offset::from(7), other, b"mine"),
            Some(Answer::Conflict(Offset::from(7)))
        );
        assert_eq!(
            conditional(&newest, Offset::from(3), author, b"other"),
            Some(Answer::Conflict(Offset::from(7)))
        );
        assert_eq!(
            conditional(&newest, Offset::from(7), author, b"mine"),
            Some(Answer::Appended(Offset::from(7)))
        );
    }

    // A reopened store keeps its id, and resumes after the newest record of any topic, at its time.
    #[test]
    fn store_resumes_after_its_newest_record() {
        let dir = tempfile::tempdir().expect("a directory");
        let author = identity::SecretKey::from_bytes(&[2; 32]).public();
        let time = |second| Timestamp::from_second(second).expect("a time");
        let entry = |second| {
            Entry {
                time: time(second),
                author,
                payload: Vec::new(),
            }
            .encode()
        };
        let db = Database::builder(dir.path()).open().expect("the store");
        let meta = db
            .keyspace(META, KeyspaceCreateOptions::default)
            .expect("the meta keyspace");
        let minted = id(&db, &meta).expect("an id");
        let keyspace = |name| {
            db.keyspace(name, KeyspaceCreateOptions::default)
                .expect("a keyspace")
        };
        let (deploy, status) = (keyspace("topic.deploy"), keyspace("topic.status"));
        for (keyspace, offset, second) in [
            (&deploy, 0, 10),
            (&status, 1, 11),
            (&deploy, 3, 13),
            (&status, 2, 12),
        ] {
            keyspace
                .insert(Offset::from(offset).to_key(), entry(second))
                .expect("an entry");
        }
        assert_eq!(
            newest([&deploy, &status]).expect("the newest record"),
            Some((Offset::from(3), time(13)))
        );
        drop((deploy, status, meta, db));
        let db = Database::builder(dir.path()).open().expect("the store");
        let meta = db
            .keyspace(META, KeyspaceCreateOptions::default)
            .expect("the meta keyspace");
        assert_eq!(id(&db, &meta).expect("the id"), minted);
    }

    /// A record of `topic`'s keyspace at `offset`, appended by the key of 2.
    fn record(offset: u64) -> Record<Vec<u8>> {
        Record {
            offset: Offset::from(offset),
            time: Timestamp::from_second(10).expect("a time"),
            author: identity::SecretKey::from_bytes(&[2; 32]).public(),
            payload: vec![1, 2, 3],
        }
    }

    // A replica ingests a leader's records in order at their offsets and takes no append; it
    // leads from its end alone; a leader ends the log at its end and takes no append after; an
    // ended log becomes a replica; and each mode holds across a reopen.
    #[tokio::test]
    async fn modes_take_their_writes_and_hold_across_a_reopen() {
        let dir = tempfile::tempdir().expect("a directory");
        let dir = dir.path().join("log");
        let author = identity::SecretKey::from_bytes(&[2; 32]).public();
        Store::create_replica(&dir).expect("the replica");
        let store = Store::open(&dir).expect("the store");
        assert_eq!(*store.mode().borrow(), Mode::Replica);
        let keyspace = store.keyspace("note").expect("the topic");
        let ingest = |offset| {
            let store = store.clone();
            let keyspace = keyspace.clone();
            async move { store.ingest(&keyspace, record(offset)).await?.await }
        };
        let append = || async {
            store
                .submit(&keyspace, author, Vec::new(), None)
                .await?
                .await
        };
        assert!(matches!(ingest(1).await, Err(Error::Unwritable { .. })));
        ingest(0).await.expect("the first record");
        ingest(1).await.expect("the second record");
        assert!(matches!(append().await, Err(Error::Unwritable { .. })));
        assert!(matches!(
            store.lead(Offset::from(5)).await,
            Err(Error::Unwritable { .. })
        ));
        let read = store
            .read_all(Offset::default(), Offset::from(2))
            .await
            .expect("the records");
        assert_eq!(
            read,
            [
                ("note".to_owned(), record(0)),
                ("note".to_owned(), record(1))
            ]
        );

        store.lead(Offset::from(2)).await.expect("the lead");
        store.lead(Offset::from(2)).await.expect("the lead again");
        assert!(matches!(ingest(2).await, Err(Error::Unwritable { .. })));
        assert_eq!(
            append().await.expect("an append"),
            Answer::Appended(Offset::from(2))
        );
        assert_eq!(store.end_log().await.expect("the end"), Offset::from(3));
        assert_eq!(
            store.end_log().await.expect("the end again"),
            Offset::from(3)
        );
        assert!(matches!(append().await, Err(Error::Unwritable { .. })));
        drop((store, keyspace));

        let store = Store::open(&dir).expect("the store");
        assert_eq!(*store.mode().borrow(), Mode::Ended(Offset::from(3)));
        assert!(matches!(
            store.lead(Offset::from(3)).await,
            Err(Error::Unwritable { .. })
        ));
        store.follow().await.expect("the follow");
        drop(store);
        let store = Store::open(&dir).expect("the store");
        assert_eq!(*store.mode().borrow(), Mode::Replica);
        assert_eq!(*store.end().borrow(), Offset::from(3));
    }
}
