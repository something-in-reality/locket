//! The events, in SlateDB.
//!
//! | Key | Value |
//! |---|---|
//! | `e`, position in big endian | the batch whose last event has this position |
//! | `k`, key | the current event of the key |
//!
//! The sequence number of a write is the position of its last event.

use std::{
    collections::BTreeMap,
    ops::Bound::{Excluded, Unbounded},
    sync::Arc,
    time::Duration,
};

use jiff::{Timestamp, fmt::serde::timestamp::millisecond};
use locket_core::{AppendError, Author, Batch, Call, Encoded, Event, Input, Key, Page, Position};
use serde::{Deserialize, Serialize};
use slatedb::{
    Db, DbIterator, DbSnapshot, KeyValue, WriteBatch,
    config::{
        CompactionWorkerOptions, CompactorOptions, GarbageCollectorDirectoryOptions,
        GarbageCollectorOptions, ScanOptions, Settings, WriteOptions,
    },
    object_store::ObjectStore,
};

use crate::{Error, blobs::Blobs};

/// The size of the batches after which a page ends.
const PAGE: usize = 1 << 20;

/// A batch in the log.
#[derive(Serialize, Deserialize)]
struct Appended {
    batch: Batch,
    author: Author,
    #[serde(with = "millisecond::required")]
    time: Timestamp,
}

impl Appended {
    /// Returns the position of the last event, and the batch.
    fn decode(entry: &KeyValue) -> Result<(u64, Self), postcard::Error> {
        let position =
            entry.key[1..].try_into().map_err(|_| postcard::Error::DeserializeBadEncoding)?;
        Ok((u64::from_be_bytes(position), postcard::from_bytes(&entry.value)?))
    }

    /// Returns the events, the last of which has the position `last`.
    fn into_events(self, last: u64) -> impl Iterator<Item = Event> {
        let Self { batch, author, time } = self;
        let first = last + 1 - batch.events.len() as u64;
        (first..).zip(batch.events).map(move |(position, (key, value))| Event {
            key,
            value,
            position: position.into(),
            time,
            author: author.clone(),
        })
    }
}

#[derive(Clone, derive_more::Debug)]
#[debug("Events")]
pub(crate) struct Events(Db);

impl Events {
    pub(crate) async fn open(storage: Arc<dyn ObjectStore>) -> Result<Self, slatedb::Error> {
        Ok(Self(Db::builder("events", storage).with_settings(settings()).build().await?))
    }

    /// Returns the current events whose keys start with one of `prefixes`.
    pub(crate) async fn current(&self, prefixes: &[Key]) -> Result<Page, Error> {
        let snapshot = self.0.snapshot()?;
        let mut events = BTreeMap::new();
        for prefix in prefixes {
            let start = format!("k{prefix}");
            let mut found = snapshot.scan_prefix_with_options(start, .., &scan()).await?;
            while let Some(entry) = found.next().await? {
                let event: Event = postcard::from_bytes(&entry.value)?;
                if event.key.starts_with(prefix) {
                    events.insert(event.position, event);
                }
            }
        }
        Ok(Page { events: events.into_values().collect(), position: snapshot.seq().into() })
    }

    /// Returns the first events after `after` whose keys start with one of `prefixes`.
    pub(crate) async fn following(&self, prefixes: &[Key], after: Position) -> Result<Page, Error> {
        let snapshot = self.0.snapshot()?;
        let mut batches = batches(&snapshot, after).await?;
        let mut page = Page { events: Vec::new(), position: snapshot.seq().into() };
        let mut size = 0;
        while let Some(entry) = batches.next().await? {
            let (last, appended) = Appended::decode(&entry)?;
            let count = page.events.len();
            page.events.extend(appended.into_events(last).filter(|event| {
                event.position > after && prefixes.iter().any(|it| event.key.starts_with(it))
            }));
            size += if page.events.len() > count { entry.value.len() } else { 0 };
            if size >= PAGE {
                page.position = last.into();
                break;
            }
        }
        Ok(page)
    }

    /// Orders the events of `batch`. The caller orders one batch at a time.
    pub(crate) async fn append(
        &self,
        batch: Batch,
        author: Author,
        blobs: &mut Blobs,
    ) -> Result<Result<Position, AppendError>, Error> {
        let snapshot = self.0.snapshot()?;
        let mut later = batches(&snapshot, batch.after).await?;
        while let Some(entry) = later.next().await? {
            let (last, appended) = Appended::decode(&entry)?;
            if appended.batch.id == batch.id {
                return Ok(Ok(last.into()));
            }
            let conflict = appended.into_events(last).find(|Event { key, position, .. }| {
                *position > batch.after
                    && (batch.events.contains_key(key)
                        || batch.reads.iter().any(|it| key.starts_with(it)))
            });
            if let Some(Event { key, .. }) = conflict {
                return Ok(Err(AppendError::Conflict(key)));
            }
        }
        let input = match &batch.call {
            Some(Call { input: Input::Request(digest), .. }) => Some(digest),
            _ => None,
        };
        let values = batch.events.values().flatten();
        for blob in values.flat_map(Encoded::blobs).chain(input) {
            let Some(is_used) = blobs.get_mut(blob) else {
                return Ok(Err(AppendError::MissingBlob(*blob)));
            };
            *is_used = true;
        }

        let last = snapshot.seq() + batch.events.len() as u64;
        if !batch.events.is_empty() {
            let appended = Appended { batch, author, time: Timestamp::now() };
            let mut write = WriteBatch::new();
            write.put(log_key(last), postcard::to_stdvec(&appended)?);
            for event in appended.into_events(last) {
                let key = format!("k{}", event.key);
                if event.value.is_some() {
                    write.put(key, postcard::to_stdvec(&event)?);
                } else {
                    write.delete(key);
                }
            }
            self.0.write_with_options(write, &WriteOptions { seqnum: last }).await?;
        }
        Ok(Ok(last.into()))
    }

    /// Writes every event to the storage.
    pub(crate) async fn write(&self) -> Result<(), slatedb::Error> {
        self.0.flush().await
    }

    /// Waits until every event that has been ordered up to now is durable.
    pub(crate) async fn durable(&self) -> Result<(), slatedb::Error> {
        let last = self.0.snapshot()?.seq();
        let mut status = self.0.subscribe();
        // The sender is dropped with the database.
        drop(status.wait_for(|status| status.durable_seq >= last).await);
        Ok(())
    }

    /// Waits until the database is closed.
    pub(crate) async fn closed(&self) {
        let mut status = self.0.subscribe();
        drop(status.wait_for(|status| status.close_reason.is_some()).await);
    }
}

fn log_key(position: u64) -> Vec<u8> {
    [b"e", &position.to_be_bytes()[..]].concat()
}

/// Returns the batches that contain the events after `position`.
async fn batches(snapshot: &DbSnapshot, position: Position) -> Result<DbIterator, slatedb::Error> {
    let start = u64::from(position).to_be_bytes();
    snapshot.scan_prefix_with_options(b"e", (Excluded(start), Unbounded), &scan()).await
}

/// Returns the options of a scan, which reads the storage in requests of 1 MiB.
fn scan() -> ScanOptions {
    ScanOptions::default().with_read_ahead_bytes(1 << 20).with_cache_blocks(true)
}

/// Returns settings with which an idle log sends a few requests per minute to the storage.
fn settings() -> Settings {
    let minute = Duration::from_mins(1);
    let garbage = Some(GarbageCollectorDirectoryOptions {
        interval: Some(60 * minute),
        min_age: 24 * 60 * minute,
        dry_run: false,
    });
    Settings {
        flush_interval: None,
        manifest_poll_interval: minute,
        compactor_options: Some(CompactorOptions {
            poll_interval: minute,
            worker: Some(CompactionWorkerOptions {
                compactions_poll_interval: minute,
                ..CompactionWorkerOptions::default()
            }),
            ..CompactorOptions::default()
        }),
        garbage_collector_options: Some(GarbageCollectorOptions {
            manifest_options: garbage,
            wal_options: garbage,
            compacted_options: garbage,
            compactions_options: garbage,
            // A directory does not support the conditional overwrites of boundary files.
            boundary_files_enabled: false,
            ..GarbageCollectorOptions::default()
        }),
        ..Settings::default()
    }
}
