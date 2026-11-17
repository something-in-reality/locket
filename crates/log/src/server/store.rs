//! [`Store`]: the log's records in fjall. One keyspace per topic holds its records, keyed by the
//! big-endian offset; a meta keyspace holds the log's id. One writer thread assigns offsets from
//! one counter, stamps each record's time, and writes each group of queued appends in one batch,
//! synced once. A failed commit stops the writer thread: fjall refuses every write after one.

use std::ops::Bound;
use std::path::Path;
use std::sync::Arc;
use std::thread;

use fjall::{Database, Keyspace, KeyspaceCreateOptions, PersistMode};
use identity::{EndpointId, Format};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot, watch};
use tracing::error;

use crate::error::{Error, Result};
use crate::offset::Offset;
use crate::record::Record;

/// The keyspace that holds the log's id.
const META: &str = "meta";

/// The key of the log's id in [`META`].
const ID: &[u8] = b"id";

/// The prefix of a topic's keyspace name.
const TOPIC: &str = "topic.";

/// The longest topic, in bytes: fjall names a keyspace in at most 255 bytes, and a topic's
/// keyspace name is [`TOPIC`] and the topic.
pub(crate) const MAX_TOPIC: usize = 255 - TOPIC.len();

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

/// An append waiting for the writer thread, and where its offset is answered.
struct Append {
    keyspace: Keyspace,
    author: EndpointId,
    payload: Vec<u8>,
    stored: oneshot::Sender<Result<Offset>>,
}

/// The log's records: the database of every topic's keyspace, the log's id, the log's end, and
/// the queue to the writer thread.
#[derive(Clone)]
pub(crate) struct Store {
    db: Database,
    id: u128,
    end: watch::Receiver<Offset>,
    appends: mpsc::Sender<Append>,
}

impl Store {
    /// Opens the store in `dir`, creating it with a new id when absent, and starts the writer
    /// thread after the newest record of any topic the store holds.
    pub(crate) fn open(dir: &Path) -> Result<Store> {
        let db = Database::builder(dir).open()?;
        let id = id(&db)?;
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
        let (appends, queued) = mpsc::channel(QUEUE);
        let writer = db.clone();
        thread::Builder::new()
            .name("belmont-log-writer".to_owned())
            .spawn(move || write(&writer, queued, &end, next, clock))
            .expect("the operating system starts the writer thread");
        Ok(Store {
            db,
            id,
            end: watched,
            appends,
        })
    }

    /// Returns the log's id, minted when the store was created.
    pub(crate) fn id(&self) -> u128 {
        self.id
    }

    /// Returns the log's end: the offset the next append takes, which advances as each batch is
    /// stored.
    pub(crate) fn end(&self) -> watch::Receiver<Offset> {
        self.end.clone()
    }

    /// Returns the keyspace of `topic`'s records, created when absent. Only an authorized writer
    /// calls it, so only an append creates storage.
    pub(crate) fn keyspace(&self, topic: &str) -> Result<Keyspace> {
        Ok(self
            .db
            .keyspace(&format!("{TOPIC}{topic}"), KeyspaceCreateOptions::default)?)
    }

    /// Completes once the writer thread has stopped, after a failed commit.
    pub(crate) async fn closed(&self) {
        self.appends.closed().await;
    }

    /// Stores `payload` in `keyspace` as `author`'s, and returns its offset once it is synced.
    ///
    /// # Errors
    ///
    /// [`Error::Store`] when its batch fails to commit, or as fjall's `Poisoned` once the writer
    /// thread has stopped after an earlier failure.
    pub(crate) async fn append(
        &self,
        keyspace: &Keyspace,
        author: EndpointId,
        payload: Vec<u8>,
    ) -> Result<Offset> {
        let poisoned = || Error::from(fjall::Error::Poisoned);
        let (stored, offset) = oneshot::channel();
        let append = Append {
            keyspace: keyspace.clone(),
            author,
            payload,
            stored,
        };
        self.appends.send(append).await.map_err(|_| poisoned())?;
        offset.await.unwrap_or_else(|_| Err(poisoned()))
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

/// Returns the log's id from `db`'s meta keyspace, minting and storing one when absent.
fn id(db: &Database) -> Result<u128> {
    let meta = db.keyspace(META, KeyspaceCreateOptions::default)?;
    if let Some(bytes) = meta.get(ID)? {
        let bytes: [u8; 16] = bytes.as_ref().try_into().map_err(|_| Error::Layout {
            expected: "a 16-byte log id",
            found: format!("{} bytes", bytes.len()),
        })?;
        return Ok(u128::from_be_bytes(bytes));
    }
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).expect("the operating system's random source fills 16 bytes");
    meta.insert(ID, bytes)?;
    db.persist(PersistMode::SyncAll)?;
    Ok(u128::from_be_bytes(bytes))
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

/// Writes each group of queued appends in one batch, synced once, from the offset `next` and the
/// time `clock`, moves the log's `end` past the batch, and answers each append with its offset.
///
/// A failed commit answers its appends with the failure and ends the thread: fjall poisons its
/// database when a commit fails, and refuses every write after. The thread also ends when every
/// queue sender is dropped.
fn write(
    db: &Database,
    mut queued: mpsc::Receiver<Append>,
    end: &watch::Sender<Offset>,
    mut next: Offset,
    mut clock: Timestamp,
) {
    while let Some(first) = queued.blocking_recv() {
        let mut group = vec![first];
        while group.len() < GROUP
            && let Ok(append) = queued.try_recv()
        {
            group.push(append);
        }
        let mut batch = db.batch().durability(Some(PersistMode::SyncAll));
        let mut answers = Vec::with_capacity(group.len());
        for append in group {
            clock = clock.max(Timestamp::now());
            let entry = Entry {
                time: clock,
                author: append.author,
                payload: append.payload,
            };
            batch.insert(&append.keyspace, next.to_key(), entry.encode());
            answers.push((append.stored, next));
            next = next.next();
        }
        if let Err(error) = batch.commit() {
            error!(%error, "committing a batch; the store stops writing");
            let error = Arc::new(error);
            for (stored, _) in answers {
                stored.send(Err(Error::Store(error.clone()))).ok();
            }
            return;
        }
        end.send_replace(next);
        for (stored, offset) in answers {
            stored.send(Ok(offset)).ok();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let minted = id(&db).expect("an id");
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
        drop((deploy, status, db));
        let db = Database::builder(dir.path()).open().expect("the store");
        assert_eq!(id(&db).expect("the id"), minted);
    }
}
