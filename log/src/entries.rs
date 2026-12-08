//! [`Entries`], the Raft log in fjall.
//!
//! The `entries` keyspace holds each entry by its big-endian index; the `raft` keyspace holds the
//! vote, the id of the last purged entry, and the store's own id.

use std::fmt::Debug;
use std::io;
use std::ops::RangeBounds;

use fjall::{Database, Keyspace, KeyspaceCreateOptions, OwnedWriteBatch, PersistMode, Readable};
use openraft::entry::RaftEntry;
use openraft::storage::{IOFlushed, RaftLogStorage};
use openraft::{LogState, OptionalSend, RaftLogReader};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::consensus::{Entry, LogId, Types, Vote, decode, encode, minted};

/// The key of the vote in the `raft` keyspace.
const VOTE: &str = "vote";

/// The key of the last purged entry's id in the `raft` keyspace.
const PURGED: &str = "purged";

/// The key of the store's id in the `raft` keyspace.
const STORE: &str = "store";

/// The Raft log of a store host, in fjall.
///
/// Every clone shares the database, so the reader [`RaftLogStorage::get_log_reader`] returns reads
/// every entry written through the store.
#[derive(Clone)]
pub(crate) struct Entries {
    db: Database,
    meta: Keyspace,
    entries: Keyspace,
}

impl Entries {
    /// Returns the Raft log in `db`'s `raft` and `entries` keyspaces, created where absent.
    pub(crate) fn new(db: Database) -> fjall::Result<Entries> {
        let meta = db.keyspace("raft", KeyspaceCreateOptions::default)?;
        let entries = db.keyspace("entries", KeyspaceCreateOptions::default)?;
        Ok(Entries { db, meta, entries })
    }

    /// Returns the store's id, made and stored the first time the store is opened.
    pub(crate) fn store(&self) -> io::Result<u128> {
        if let Some(store) = self.get(STORE)? {
            return Ok(store);
        }
        let store = minted();
        let mut batch = self.db.batch().durability(Some(PersistMode::SyncAll));
        self.put(&mut batch, STORE, &store);
        batch.commit().map_err(io::Error::other)?;
        Ok(store)
    }

    /// Returns the value stored at `key` of the `raft` keyspace.
    fn get<T: DeserializeOwned>(&self, key: &str) -> io::Result<Option<T>> {
        let bytes = self.meta.get(key).map_err(io::Error::other)?;
        bytes.map(|bytes| decode(&bytes)).transpose()
    }

    /// Adds the write of `value` at `key` of the `raft` keyspace to `batch`.
    fn put(&self, batch: &mut OwnedWriteBatch, key: &str, value: &impl Serialize) {
        batch.insert(&self.meta, key, encode(value));
    }
}

impl RaftLogReader<Types> for Entries {
    async fn try_get_log_entries<RB>(&mut self, range: RB) -> io::Result<Vec<Entry>>
    where
        RB: RangeBounds<u64> + Clone + Debug + OptionalSend,
    {
        let start = range.start_bound().map(|index| index.to_be_bytes());
        let end = range.end_bound().map(|index| index.to_be_bytes());
        // A snapshot of the database: the writes made during the scan are not seen.
        let mut entries = Vec::<Entry>::new();
        for item in self.db.snapshot().range(&self.entries, (start, end)) {
            let (key, value) = item.into_inner().map_err(io::Error::other)?;
            let index = index(&key)?;
            let entry: Entry = decode(&value)?;
            if entry.index() != index {
                return Err(invalid(format!(
                    "entry {} stored at index {index}",
                    entry.log_id()
                )));
            }
            if let Some(previous) = entries.last()
                && previous.index() + 1 != index
            {
                return Err(invalid(format!(
                    "entry at index {index} follows index {}",
                    previous.index()
                )));
            }
            entries.push(entry);
        }
        Ok(entries)
    }

    async fn read_vote(&mut self) -> io::Result<Option<Vote>> {
        self.get(VOTE)
    }
}

impl RaftLogStorage<Types> for Entries {
    type LogReader = Self;

    async fn get_log_state(&mut self) -> io::Result<LogState<Types>> {
        let last_purged_log_id = self.get::<LogId>(PURGED)?;
        let last_log_id = match self.entries.last_key_value() {
            Some(item) => {
                let value = item.value().map_err(io::Error::other)?;
                Some(decode::<Entry>(&value)?.log_id())
            }
            // No entry was written, or every entry is purged.
            None => last_purged_log_id.clone(),
        };
        Ok(LogState {
            last_purged_log_id,
            last_log_id,
        })
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        self.clone()
    }

    async fn save_vote(&mut self, vote: &Vote) -> io::Result<()> {
        // The vote is on disk before this returns.
        let mut batch = self.db.batch().durability(Some(PersistMode::SyncAll));
        self.put(&mut batch, VOTE, vote);
        tokio::task::spawn_blocking(move || batch.commit())
            .await
            .map_err(io::Error::other)?
            .map_err(io::Error::other)
    }

    async fn append<I>(&mut self, entries: I, callback: IOFlushed<Types>) -> io::Result<()>
    where
        I: IntoIterator<Item = Entry> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        let mut batch = self.db.batch();
        for entry in entries {
            batch.insert(&self.entries, entry.index().to_be_bytes(), encode(&entry));
        }
        // The entries are readable when this returns.
        batch.commit().map_err(io::Error::other)?;
        // Every keyspace shares one journal: syncing it makes the entries durable, with every
        // earlier write, such as a truncation.
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || {
            callback.io_completed(db.persist(PersistMode::SyncAll).map_err(io::Error::other));
        });
        Ok(())
    }

    async fn truncate_after(&mut self, last_log_id: Option<LogId>) -> io::Result<()> {
        let start = last_log_id.map_or(0, |log_id| log_id.index() + 1);
        // One batch: removing entries one by one would leave a hole on a crash.
        let mut batch = self.db.batch();
        for item in self.entries.range(start.to_be_bytes()..) {
            batch.remove(&self.entries, item.key().map_err(io::Error::other)?);
        }
        // A crash may bring the removed entries back, and Raft truncates them again; the next
        // append's sync persists the truncation before the entries that replace them.
        batch.commit().map_err(io::Error::other)
    }

    async fn purge(&mut self, log_id: LogId) -> io::Result<()> {
        // Every entry up to the previous purge is removed already.
        let start = self
            .get::<LogId>(PURGED)?
            .map_or(0, |purged| purged.index() + 1);
        let end = log_id.index();
        let mut batch = self.db.batch();
        self.put(&mut batch, PURGED, &log_id);
        if start <= end {
            for item in self.entries.range(start.to_be_bytes()..=end.to_be_bytes()) {
                batch.remove(&self.entries, item.key().map_err(io::Error::other)?);
            }
        }
        // A crash that loses the batch brings back the entries with the previous purge, and Raft
        // purges them again.
        batch.commit().map_err(io::Error::other)
    }
}

/// Returns the index a key of the `entries` keyspace holds.
fn index(key: &[u8]) -> io::Result<u64> {
    let bytes = key
        .try_into()
        .map_err(|_| invalid(format!("entry key of {} bytes", key.len())))?;
    Ok(u64::from_be_bytes(bytes))
}

/// Returns the error of stored data that is not what the store writes.
fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
