//! [`Store`], the log's records in fjall.
//!
//! One keyspace per topic holds its records, keyed by big-endian offset; a meta keyspace holds the
//! log's id, the store's [`Role`] and its newest record naming a leader. One writer
//! thread assigns offsets, stamps times, checks conditional records, ingests a leader's records,
//! changes the role, and writes each group of queued writes in one fjall write batch, synced once.
//! A batch a writer commits sits whole in one group, and fjall writes the group to its journal as
//! one entry, recovered whole or not at all: no crash stores part of a batch. A record naming
//! another leader is stored in the batch that stops the store's appends, so the leader it names
//! finds the log's end at that record. A failed commit stops the thread, as fjall refuses every
//! later write.

use std::collections::HashMap;
use std::ops::{Bound, Range};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use fjall::{Database, Keyspace, KeyspaceCreateOptions, PersistMode};
use identity::{EndpointId, Format, Report};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot, watch};
use tracing::error;

use crate::error::{Error, Result};
use crate::offset::Offset;
use crate::protocol::{Committed, Named};
use crate::record::Record;
use crate::topic::{MAX_TOPIC, Topic};

/// The keyspace that holds the log's id.
const META: &str = "meta";

/// The key of the log's id in [`META`].
const ID: &[u8] = b"id";

/// The key in [`META`] of a replica: a store that ingests a leader's records and takes no append.
const REPLICA: &[u8] = b"replica";

/// The key in [`META`] of the machine the store runs on.
const MACHINE: &[u8] = b"machine";

/// The key in [`META`] of the newest record naming a leader: its offset's key, then the leader.
const LEADER: &[u8] = b"leader";

/// The prefix of a topic's keyspace name.
const TOPIC: &str = "topic.";

/// A topic's keyspace name, [`TOPIC`] and the topic, fits fjall's 255 bytes.
const _: () = assert!(TOPIC.len() + MAX_TOPIC == 255);

/// How many appends wait for the writer thread.
const QUEUE: usize = 1024;

/// The most writes one fjall batch holds.
const GROUP: usize = 256;

/// The most records one read returns.
pub(crate) const READ: usize = 256;

/// A record as its keyspace holds it, beside its offset, the key.
#[derive(Serialize, Deserialize)]
struct Entry {
    time: Timestamp,
    author: EndpointId,
    payload: Vec<u8>,
}

impl Format for Entry {
    const NAME: &'static str = "a stored record";
}

/// A store's role in the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// The store holds the log's end: once its process has taken the lead
    /// ([`Server::run`](super::Server::run)), it takes appends while no record names another
    /// leader, and once one does, takes none.
    Leader,
    /// The store follows the log: it ingests another store's records at their offsets.
    Replica,
}

/// What a store is: its stored role, its newest record naming a leader, and whether this process
/// has taken the lead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct State {
    pub(crate) role: Role,
    pub(crate) named: Option<Named>,
    pub(crate) leads: bool,
}

impl State {
    /// Returns the leader the store's newest record naming one names.
    pub(crate) fn leader(&self) -> Option<EndpointId> {
        self.named.map(|named| named.leader)
    }

    /// Returns whether the store of `host` takes appends: it has taken the lead, and no record
    /// names another leader.
    pub(crate) fn takes(&self, host: EndpointId) -> bool {
        self.leads && self.leader().is_none_or(|leader| leader == host)
    }

    /// Returns whether the store of `host` hands the log over: it is the leader, and a record
    /// names another.
    pub(crate) fn hands_over(&self, host: EndpointId) -> bool {
        self.role == Role::Leader && self.leader().is_some_and(|leader| leader != host)
    }
}

/// A writer's batch waiting for the writer thread: its author and records.
struct Commit {
    author: EndpointId,
    puts: Vec<Put>,
    stored: oneshot::Sender<Result<Committed>>,
}

/// One record of a batch: its topic's keyspace, its payload, for a conditional record the offset
/// its topic's records must end before, and the leader it names, if any.
pub(crate) struct Put {
    pub(crate) keyspace: Keyspace,
    pub(crate) payload: Vec<u8>,
    pub(crate) end: Option<Offset>,
    pub(crate) leader: Option<EndpointId>,
}

/// A leader's record waiting for the writer thread, with the leader it names, if any.
struct Ingest {
    keyspace: Keyspace,
    record: Record<Vec<u8>>,
    leader: Option<EndpointId>,
    stored: oneshot::Sender<Result<()>>,
}

/// What the writer thread takes, in order.
enum Write {
    /// A batch, stored while the store leads.
    Commit(Commit),
    /// A leader's record, stored at its offset while the store is a replica.
    Ingest(Ingest),
    /// A change of role, stored with the writes queued before it, answered with the store's
    /// end.
    Role(Change, oneshot::Sender<Result<Offset>>),
}

/// A change of a store's [`Role`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    /// A store whose newest record naming a leader names its host, or that holds none, takes
    /// the lead; a store that leads keeps it.
    Lead,
    /// A store that takes no append becomes a replica; a replica stays one.
    Follow,
    /// The store takes the leader's id: an empty store as it is, a replica after discarding its
    /// records.
    Adopt(u128),
}

/// A topic's newest record, as the writer thread holds it: its offset, author and payload.
type Newest = Option<(Offset, EndpointId, Vec<u8>)>;

/// The log's records in fjall, and the queue to the writer thread.
#[derive(Clone)]
pub(crate) struct Store {
    db: Database,
    meta: Keyspace,
    host: EndpointId,
    id: Arc<Mutex<u128>>,
    end: watch::Receiver<Offset>,
    state: watch::Receiver<State>,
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

    /// Opens the store of `host` in `dir`, creating it as a leader with a new id if absent, and
    /// starts the writer thread after its newest record, in its stored state.
    pub(crate) fn open(dir: &Path, host: EndpointId) -> Result<Store> {
        let db = Database::builder(dir).open()?;
        let meta = db.keyspace(META, KeyspaceCreateOptions::default)?;
        let id = id(&db, &meta)?;
        let state = state(&meta)?;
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
        let (states, watched_state) = watch::channel(state);
        let (writes, queued) = mpsc::channel(QUEUE);
        let writer = Writer {
            db: db.clone(),
            meta: meta.clone(),
            host,
            end,
            published: states,
            state,
            next,
            clock,
            topics: HashMap::new(),
        };
        thread::Builder::new()
            .name("locket-log-writer".to_owned())
            .spawn(move || writer.run(queued))
            .expect("the operating system starts the writer thread");
        Ok(Store {
            db,
            meta,
            host,
            id: Arc::new(Mutex::new(id)),
            end: watched,
            state: watched_state,
            writes,
        })
    }

    /// Returns the log's id, minted when the store was created or adopted from its leader.
    pub(crate) fn id(&self) -> u128 {
        *self.id.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records `machine` as the machine the store runs on; a store recorded on another machine
    /// takes a new id. Called before the store takes any write.
    ///
    /// # Errors
    ///
    /// [`Error::Store`] if the machine or the id cannot be stored.
    pub(crate) fn place(&self, machine: &str) -> Result<()> {
        let recorded = self.meta.get(MACHINE)?;
        if recorded.as_deref() == Some(machine.as_bytes()) {
            return Ok(());
        }
        let mut held = self.id.lock().unwrap_or_else(PoisonError::into_inner);
        let mut batch = self.db.batch().durability(Some(PersistMode::SyncAll));
        let renewed = recorded.is_some().then(minted);
        if let Some(bytes) = renewed {
            batch.insert(&self.meta, ID, bytes);
        }
        batch.insert(&self.meta, MACHINE, machine.as_bytes());
        batch.commit()?;
        if let Some(bytes) = renewed {
            *held = u128::from_be_bytes(bytes);
        }
        Ok(())
    }

    /// Returns the endpoint of the host the store is on.
    pub(crate) fn host(&self) -> EndpointId {
        self.host
    }

    /// Takes the leader's `id` as the log's, and returns whether the store discarded records to
    /// take it: a store without records adopts it, a replica holding another id's records, as a
    /// leader restored from a snapshot leaves it, discards them, and any other store must hold
    /// that log.
    ///
    /// # Errors
    ///
    /// [`Error::Layout`] if the store, not a replica, holds another log's records, and
    /// [`Error::Store`] if the change cannot be stored.
    pub(crate) async fn adopt(&self, id: u128) -> Result<bool> {
        let held = self.id();
        if held == id {
            return Ok(false);
        }
        let discards = *self.end.borrow() != Offset::default();
        if discards && self.state.borrow().role != Role::Replica {
            return Err(Error::Layout {
                expected: "the records of the log it follows",
                found: format!("the records of another log, {held:032x}"),
            });
        }
        self.change(Change::Adopt(id)).await?;
        *self.id.lock().unwrap_or_else(PoisonError::into_inner) = id;
        Ok(discards)
    }

    /// Returns the store's state.
    pub(crate) fn state(&self) -> watch::Receiver<State> {
        self.state.clone()
    }

    /// Returns the log's end: the offset the next append takes.
    pub(crate) fn end(&self) -> watch::Receiver<Offset> {
        self.end.clone()
    }

    /// Returns the keyspace of `topic`'s records, created if absent.
    ///
    /// Only an authorized append or a leader's record calls it, so only a stored record creates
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

    /// Queues a leader's `record`, naming `leader` if any, to be stored in `keyspace` as it is,
    /// at its offset, and returns the future of its storing.
    ///
    /// # Errors
    ///
    /// From the future: [`Error::Unwritable`] if the store is not a replica whose end is the
    /// record's offset, and [`Error::Store`] as for [`Store::submit`].
    pub(crate) async fn ingest(
        &self,
        keyspace: &Keyspace,
        record: Record<Vec<u8>>,
        leader: Option<EndpointId>,
    ) -> Result<impl Future<Output = Result<()>> + use<>> {
        let (stored, answer) = oneshot::channel();
        let ingest = Ingest {
            keyspace: keyspace.clone(),
            record,
            leader,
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
        self.queue(Write::Role(change, changed)).await?;
        answer
            .await
            .unwrap_or_else(|_| Err(Error::from(fjall::Error::Poisoned)))
    }

    /// Makes this store, whose newest record naming a leader names its host, or that holds none,
    /// the log's leader, and returns its end, where it leads from. A store that leads keeps the
    /// lead.
    ///
    /// # Errors
    ///
    /// [`Error::Unwritable`] if the store's newest record naming a leader names another, and
    /// [`Error::Store`] if the change cannot be stored.
    pub(crate) async fn lead(&self) -> Result<Offset> {
        self.change(Change::Lead).await
    }

    /// Makes this store, which takes no append, a replica; a replica stays one.
    ///
    /// # Errors
    ///
    /// [`Error::Unwritable`] if the store takes appends, and [`Error::Store`] if the change
    /// cannot be stored.
    pub(crate) async fn follow(&self) -> Result<()> {
        self.change(Change::Follow).await.map(drop)
    }

    /// Returns up to [`READ`] records of every topic from `from` and below `end`, in offset
    /// order, each with its topic.
    ///
    /// The log's offsets are dense, so reading each topic below `from` plus [`READ`] suffices.
    ///
    /// # Errors
    ///
    /// [`Error::Layout`] if a keyspace's name is no topic, and [`Error::Store`] or
    /// [`Error::Entry`] if a record cannot be read.
    pub(crate) async fn read_all(
        &self,
        from: Offset,
        end: Offset,
    ) -> Result<Vec<(Topic, Record<Vec<u8>>)>> {
        let bound = Offset::from(u64::from(from).saturating_add(READ as u64)).min(end);
        if bound <= from {
            return Ok(Vec::new());
        }
        let keyspaces = self
            .db
            .list_keyspace_names()
            .iter()
            .filter_map(|name| name.strip_prefix(TOPIC).map(str::to_owned))
            .map(|name| {
                let topic = name.parse::<Topic>().map_err(|_| Error::Layout {
                    expected: "a topic as a keyspace's name",
                    found: name.clone(),
                })?;
                Ok((topic, self.keyspace(&name)?))
            })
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

    /// Queues `puts`, a batch, to be stored as `author`'s, and returns the future of its answer:
    /// its offsets once synced.
    ///
    /// Batches are stored in queue order, each at consecutive offsets, whole or not at all;
    /// those the writer thread finds queued together commit in one fjall batch. A conditional
    /// record is held to its topic as the log stood before the batch, as etcd's `Txn` compares
    /// before it writes: if the topic holds a record at or after the record's end, nothing is
    /// stored and the answer is [`Committed::Conflict`], unless that record is this author's with
    /// this payload, the batch delivered again, which is answered with its offsets.
    ///
    /// # Errors
    ///
    /// When queueing and from the future: [`Error::Store`] if the store fails, as fjall's
    /// `Poisoned` once the writer thread has stopped.
    pub(crate) async fn submit(
        &self,
        author: EndpointId,
        puts: Vec<Put>,
    ) -> Result<impl Future<Output = Result<Committed>> + use<>> {
        let (stored, answer) = oneshot::channel();
        let commit = Commit {
            author,
            puts,
            stored,
        };
        self.queue(Write::Commit(commit)).await?;
        Ok(async move {
            answer
                .await
                .unwrap_or_else(|_| Err(Error::from(fjall::Error::Poisoned)))
        })
    }

    /// Returns up to [`READ`] of `topic`'s records from `from`, in order, below `end` if given.
    ///
    /// A topic nobody has written has no keyspace and no records.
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
            .field("state", &*self.state.borrow())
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

/// Returns the store's state from `meta`, before its process takes the lead: a replica if it
/// holds [`REPLICA`], else the leader, and the record naming a leader [`LEADER`] holds.
fn state(meta: &Keyspace) -> Result<State> {
    let role = if meta.contains_key(REPLICA)? {
        Role::Replica
    } else {
        Role::Leader
    };
    let named = meta.get(LEADER)?.map(|bytes| named(&bytes)).transpose()?;
    Ok(State {
        role,
        named,
        leads: false,
    })
}

/// Returns the record naming a leader `bytes` holds: its offset's key, then the leader's id.
fn named(bytes: &[u8]) -> Result<Named> {
    let layout = || Error::Layout {
        expected: "an 8-byte offset and an endpoint id as the leader",
        found: format!("{bytes:02x?}"),
    };
    let (at, leader) = bytes.split_at_checked(8).ok_or_else(layout)?;
    let leader: [u8; 32] = leader.try_into().map_err(|_| layout())?;
    Ok(Named {
        at: Offset::from_key(at).ok_or_else(layout)?,
        leader: EndpointId::from_bytes(&leader).map_err(|_| layout())?,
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

/// Returns the newest record of `keyspace`, from `held` or else from storage, adding it to
/// `held`.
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

/// Returns how a conditional record finds its topic's newest record, `newest`, or `None` if it
/// is stored.
///
/// If `newest` is at or after `end`, it is `Ok` with its offset when it is `author`'s `payload`
/// delivered again, else `Err` with its offset, a conflict.
fn conditional(
    newest: &Newest,
    end: Offset,
    author: EndpointId,
    payload: &[u8],
) -> Option<Result<Offset, Offset>> {
    let (offset, newest_author, newest_payload) = newest.as_ref()?;
    (*offset >= end).then(|| {
        if *newest_author == author && newest_payload == payload {
            Ok(*offset)
        } else {
            Err(*offset)
        }
    })
}

/// The writer thread's state: the database and its meta keyspace, the store's host, the log's end
/// and the store's state it publishes, the state as of the writes taken so far, the offset the
/// next record takes, the log's clock, and each topic's newest record it has read.
struct Writer {
    db: Database,
    meta: Keyspace,
    host: EndpointId,
    end: watch::Sender<Offset>,
    published: watch::Sender<State>,
    state: State,
    next: Offset,
    clock: Timestamp,
    topics: HashMap<String, Newest>,
}

/// Where a write in a batch is answered once the batch commits.
enum Answered {
    /// A batch, stored at these offsets.
    Commit(oneshot::Sender<Result<Committed>>, Range<Offset>),
    /// An ingested record.
    Ingest(oneshot::Sender<Result<()>>),
    /// A change of role, answered with the end.
    Role(oneshot::Sender<Result<Offset>>),
}

impl Writer {
    /// Writes each group of queued writes in one batch, synced once, moves the log's end past
    /// the batch and publishes the state it leaves, and answers each write: a writer's batch with
    /// its offsets, or, for a conditional record its topic has moved past, as [`conditional`]
    /// finds it; a write the state refuses with [`Error::Unwritable`]. Each write is taken in the
    /// state the writes before it in the group leave, so no append after a record naming another
    /// leader is stored.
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
            let mut answers = Vec::with_capacity(group.len());
            for write in group {
                match write {
                    Write::Commit(commit) => {
                        if let Some(answered) = self.commit(&mut batch, commit) {
                            answers.push(answered);
                        }
                    }
                    Write::Ingest(ingest) => {
                        if let Some(answered) = self.ingest(&mut batch, ingest) {
                            answers.push(answered);
                        }
                    }
                    Write::Role(change, changed) => match self.change(&mut batch, change) {
                        Ok(()) => answers.push(Answered::Role(changed)),
                        Err(error) => drop(changed.send(Err(error))),
                    },
                }
            }
            if let Err(error) = batch.commit() {
                error!(error = %Report::new(&error), "failed to commit batch");
                let error = Arc::new(error);
                for answered in answers {
                    let failed = || Error::Store(error.clone());
                    match answered {
                        Answered::Commit(stored, _) => drop(stored.send(Err(failed()))),
                        Answered::Ingest(stored) => drop(stored.send(Err(failed()))),
                        Answered::Role(changed) => drop(changed.send(Err(failed()))),
                    }
                }
                return;
            }
            self.end.send_replace(self.next);
            self.published.send_replace(self.state);
            for answered in answers {
                match answered {
                    Answered::Commit(stored, offsets) => {
                        drop(stored.send(Ok(Committed::Stored(offsets))));
                    }
                    Answered::Ingest(stored) => drop(stored.send(Ok(()))),
                    Answered::Role(changed) => drop(changed.send(Ok(self.next))),
                }
            }
        }
    }

    /// Adds `commit`'s records to `batch` at consecutive offsets while the store takes appends,
    /// and returns where it is answered once the batch commits; answers it at once when it is
    /// refused, a conditional record conflicts, or the batch was stored before.
    ///
    /// Every condition is checked before any record is added, so the batch is added whole or not
    /// at all. A record naming another leader is the last the store takes, so a batch holding
    /// one before its last record is refused. A batch delivered again is found by its conditional
    /// record at `index`, stored at the offset `index` past the batch's first.
    fn commit(&mut self, batch: &mut fjall::OwnedWriteBatch, commit: Commit) -> Option<Answered> {
        if !self.state.takes(self.host) {
            let leader = self.state.leader();
            commit.stored.send(Ok(Committed::NotLeader(leader))).ok();
            return None;
        }
        let last = commit.puts.len().saturating_sub(1);
        let early = commit.puts[..last].iter().find_map(|put| {
            let named = put.leader.filter(|named| *named != self.host)?;
            Some(format!(
                "record naming leader `{named}` is not the last of its batch"
            ))
        });
        if let Some(reason) = early {
            commit.stored.send(Ok(Committed::Refused(reason))).ok();
            return None;
        }
        let count = commit.puts.len() as u64;
        let held = commit.puts.iter().enumerate().find_map(|(index, put)| {
            let end = put.end?;
            let newest = match newest_in(&mut self.topics, &put.keyspace) {
                Ok(newest) => newest,
                Err(error) => return Some(Err(error)),
            };
            let found = conditional(newest, end, commit.author, &put.payload)?;
            let first = found
                .ok()
                .and_then(|offset| u64::from(offset).checked_sub(index as u64));
            Some(Ok(match (first, found) {
                (Some(first), _) => Committed::Stored(first.into()..(first + count).into()),
                (None, Ok(newest) | Err(newest)) => Committed::Conflict { index, newest },
            }))
        });
        if let Some(answer) = held {
            commit.stored.send(answer).ok();
            return None;
        }
        let first = self.next;
        for put in commit.puts {
            self.clock = self.clock.max(Timestamp::now());
            let record = Record {
                offset: self.next,
                time: self.clock,
                author: commit.author,
                payload: put.payload,
            };
            self.insert(batch, &put.keyspace, record, put.leader);
        }
        Some(Answered::Commit(commit.stored, first..self.next))
    }

    /// Adds `ingest`'s record to `batch` at its own offset while the store is a replica whose end
    /// is that offset, and returns where it is answered once the batch commits; answers it at
    /// once when it is refused.
    fn ingest(&mut self, batch: &mut fjall::OwnedWriteBatch, ingest: Ingest) -> Option<Answered> {
        let offset = ingest.record.offset;
        let refusal = match self.state.role {
            Role::Replica if offset == self.next => None,
            Role::Replica => Some(format!(
                "the replica's next record is at offset {}, not {offset}",
                self.next
            )),
            Role::Leader => Some(String::from("the store ingests no record as the leader")),
        };
        if let Some(reason) = refusal {
            ingest.stored.send(Err(Error::Unwritable { reason })).ok();
            return None;
        }
        self.clock = self.clock.max(ingest.record.time);
        self.insert(batch, &ingest.keyspace, ingest.record, ingest.leader);
        Some(Answered::Ingest(ingest.stored))
    }

    /// Adds `record`, naming `leader` if any, to `batch` in `keyspace` at its offset, holds it as
    /// its topic's newest, stores the leader it names, and moves the next offset past it, which
    /// it returns.
    fn insert(
        &mut self,
        batch: &mut fjall::OwnedWriteBatch,
        keyspace: &Keyspace,
        record: Record<Vec<u8>>,
        leader: Option<EndpointId>,
    ) -> Offset {
        if let Some(leader) = leader {
            let at = record.offset;
            batch.insert(
                &self.meta,
                LEADER,
                [&at.to_key()[..], leader.as_bytes()].concat(),
            );
            self.state.named = Some(Named { at, leader });
        }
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

    /// Adds `change` of the store to `batch`, and moves the store's state to the one it leaves.
    fn change(&mut self, batch: &mut fjall::OwnedWriteBatch, change: Change) -> Result<()> {
        let state = self.state;
        let refused = || {
            let reason = format!("the store takes no {change:?} as {state:?}");
            Err(Error::Unwritable { reason })
        };
        match change {
            Change::Lead if state.leader().is_none_or(|leader| leader == self.host) => {
                batch.remove(&self.meta, REPLICA);
                self.state.role = Role::Leader;
                self.state.leads = true;
                Ok(())
            }
            Change::Follow if !state.takes(self.host) => {
                batch.insert(&self.meta, REPLICA, []);
                self.state.role = Role::Replica;
                Ok(())
            }
            // Each topic is cleared before the batch stores the id: a store stopped between them
            // still holds the previous id, and discards again when it next follows.
            Change::Adopt(id) if state.role == Role::Replica || self.next == Offset::default() => {
                for name in self.db.list_keyspace_names().iter() {
                    if name.starts_with(TOPIC) {
                        self.db
                            .keyspace(name, KeyspaceCreateOptions::default)?
                            .clear()?;
                    }
                }
                batch.insert(&self.meta, ID, id.to_be_bytes());
                batch.remove(&self.meta, LEADER);
                self.state.named = None;
                self.next = Offset::default();
                self.clock = Timestamp::UNIX_EPOCH;
                self.topics.clear();
                Ok(())
            }
            Change::Lead | Change::Follow | Change::Adopt(_) => refused(),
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
            Some(Err(Offset::from(7)))
        );
        assert_eq!(
            conditional(&newest, Offset::from(3), author, b"other"),
            Some(Err(Offset::from(7)))
        );
        assert_eq!(
            conditional(&newest, Offset::from(7), author, b"mine"),
            Some(Ok(Offset::from(7)))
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

    // A store keeps its id on the machine it first records, and takes a new one once on each
    // other machine.
    #[test]
    fn a_store_on_another_machine_takes_a_new_id() {
        let dir = tempfile::tempdir().expect("a directory");
        let placed = |machine| {
            let store = Store::open(dir.path(), endpoint(5)).expect("the store");
            store.place(machine).expect("the machine");
            store.id()
        };
        let created = Store::open(dir.path(), endpoint(5))
            .expect("the store")
            .id();
        assert_eq!(placed("first"), created);
        assert_eq!(placed("first"), created);
        let second = placed("second");
        assert_ne!(second, created);
        assert_eq!(placed("second"), second);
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

    /// An unconditional record of `keyspace` with an empty payload.
    fn put(keyspace: &Keyspace) -> Put {
        Put {
            keyspace: keyspace.clone(),
            payload: Vec::new(),
            end: None,
            leader: None,
        }
    }

    // A batch whose second record's condition fails stores nothing, its first record included,
    // and names that record; a batch whose conditions hold stores every record at consecutive
    // offsets, and the same batch delivered again is answered with those offsets.
    #[tokio::test]
    async fn batch_commits_whole_or_not_at_all() {
        let dir = tempfile::tempdir().expect("a directory");
        let author = identity::SecretKey::from_bytes(&[2; 32]).public();
        let store = Store::open(dir.path(), endpoint(5)).expect("the store");
        store.lead().await.expect("the lead");
        let note = store.keyspace("note").expect("the topic");
        let mark = store.keyspace("mark").expect("the topic");
        let commit = |puts| {
            let store = store.clone();
            async move { store.submit(author, puts).await?.await }
        };
        let after = |payload: &[u8], end| Put {
            end: Some(Offset::from(end)),
            payload: payload.to_vec(),
            ..put(&note)
        };
        let at = |first: u64, end: u64| Committed::Stored(first.into()..end.into());

        assert_eq!(commit(vec![put(&note)]).await.expect("a batch"), at(0, 1));
        let stale = vec![put(&mark), after(b"stale", 0)];
        assert_eq!(
            commit(stale).await.expect("an answer"),
            Committed::Conflict {
                index: 1,
                newest: Offset::from(0)
            }
        );
        assert_eq!(*store.end().borrow(), Offset::from(1));
        let marks = store.read("mark", Offset::default(), None).await;
        assert!(marks.expect("the records").is_empty());

        let fresh = || vec![put(&mark), after(b"fresh", 1)];
        assert_eq!(commit(fresh()).await.expect("a batch"), at(1, 3));
        assert_eq!(commit(fresh()).await.expect("the batch again"), at(1, 3));
        assert_eq!(*store.end().borrow(), Offset::from(3));
    }

    /// Returns the endpoint of the key of `seed`.
    fn endpoint(seed: u8) -> EndpointId {
        identity::SecretKey::from_bytes(&[seed; 32]).public()
    }

    // A replica ingests a leader's records in order at their offsets and refuses appends,
    // naming the leader it knows; it leads once its newest record naming a leader names its host,
    // and not before. A leader takes a batch naming another leader at its last record alone, and
    // no append after. A reopened leader takes no append until it takes the lead again; each role,
    // and the record naming a leader, hold across a reopen.
    #[tokio::test]
    async fn roles_take_their_writes_and_hold_across_a_reopen() {
        let dir = tempfile::tempdir().expect("a directory");
        let dir = dir.path().join("log");
        let (host, other) = (endpoint(5), endpoint(6));
        let author = endpoint(2);
        Store::create_replica(&dir).expect("the replica");
        let store = Store::open(&dir, host).expect("the store");
        assert_eq!(store.state.borrow().role, Role::Replica);
        let keyspace = store.keyspace("note").expect("the topic");
        let ingest = |offset, leader| {
            let store = store.clone();
            let keyspace = keyspace.clone();
            async move { store.ingest(&keyspace, record(offset), leader).await?.await }
        };
        let naming = |leader| Put {
            leader: Some(leader),
            ..put(&keyspace)
        };
        let commit = |puts| {
            let store = store.clone();
            async move { store.submit(author, puts).await?.await }
        };
        let elsewhere = |leader| Committed::NotLeader(Some(leader));
        assert!(matches!(
            ingest(1, None).await,
            Err(Error::Unwritable { .. })
        ));
        ingest(0, None).await.expect("the first record");
        ingest(1, Some(other))
            .await
            .expect("a record naming another");
        let refused = commit(vec![put(&keyspace)]).await.expect("an answer");
        assert_eq!(refused, elsewhere(other));
        assert!(matches!(store.lead().await, Err(Error::Unwritable { .. })));
        let read = store
            .read_all(Offset::default(), Offset::from(2))
            .await
            .expect("the records");
        let note: Topic = "note".parse().expect("a topic");
        assert_eq!(read, [(note.clone(), record(0)), (note, record(1))]);

        ingest(2, Some(host))
            .await
            .expect("a record naming the host");
        assert_eq!(store.lead().await.expect("the lead"), Offset::from(3));
        assert_eq!(store.lead().await.expect("the lead again"), Offset::from(3));
        assert!(matches!(
            ingest(3, None).await,
            Err(Error::Unwritable { .. })
        ));
        assert!(matches!(
            store.follow().await,
            Err(Error::Unwritable { .. })
        ));
        let stored = |first: u64, end: u64| Committed::Stored(first.into()..end.into());
        let renamed = vec![naming(host), put(&keyspace)];
        assert_eq!(commit(renamed).await.expect("a batch"), stored(3, 5));
        let early = vec![naming(other), put(&keyspace)];
        let refused = commit(early).await.expect("an answer");
        assert!(matches!(refused, Committed::Refused(_)), "{refused:?}");
        let last = vec![put(&keyspace), naming(other)];
        assert_eq!(commit(last).await.expect("a batch"), stored(5, 7));
        let refused = commit(vec![put(&keyspace)]).await.expect("an answer");
        assert_eq!(refused, elsewhere(other));
        drop((store, keyspace));

        let store = Store::open(&dir, host).expect("the store");
        let handing = State {
            role: Role::Leader,
            named: Some(Named {
                at: Offset::from(6),
                leader: other,
            }),
            leads: false,
        };
        assert_eq!(*store.state.borrow(), handing);
        assert_eq!(*store.end.borrow(), Offset::from(7));
        store.follow().await.expect("the follow");
        drop(store);
        let store = Store::open(&dir, host).expect("the store");
        assert_eq!(store.state.borrow().role, Role::Replica);
        assert_eq!(store.state.borrow().leader(), Some(other));

        let fresh = dir.with_file_name("fresh");
        let store = Store::open(&fresh, host).expect("the store");
        let keyspace = store.keyspace("note").expect("the topic");
        let submitted = store.submit(author, vec![put(&keyspace)]).await;
        let refused = submitted.expect("a queued batch").await.expect("an answer");
        assert_eq!(refused, Committed::NotLeader(None));
    }
}
