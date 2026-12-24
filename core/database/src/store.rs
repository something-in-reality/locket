//! The events, in SlateDB: sorted keys whose every byte is an object of the locket's storage.
//!
//! | Key | Value |
//! |---|---|
//! | `l` | the last position given |
//! | `o`, a position that an opening went on from | the last position before that opening |
//! | `e`, topic, 0, position | the event, a [`Record`] |
//! | `n`, topic, 0, whether it has a key, key | the position of its newest event, and whether that has a value |
//! | `f`, id | the [`File`], which is in the storage |
//! | `f`, id, position | nothing: the event names the file |
//!
//! An append, and what the retention deletes of a topic, is one batch: all of it is in the storage
//! once the batch returns, or none of it is. Batches are written one at a time, and no page is read
//! meanwhile, so nobody reads an event that a power cut then takes back.
//!
//! One process has the log: another that opens it shuts the first out at its next write, which
//! SlateDB calls fencing. Which one may is what the log's [`Head`] says.
//!
//! A log may be made from a [`copy`](Store::copy) of itself after it went on without it, and its
//! readers then have positions that the copy never gave. So each time it is opened, its positions go
//! on from the time in milliseconds, which is past every position given before, and a read from a
//! position that was given elsewhere is refused.
//!
//! An event has the time that its host's clock says.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use object_store::ObjectStoreExt as _;
use object_store::path::Path as Location;
use schema::database::{File, Id, Page, Position, Put, Record, Start};
use schema::{Caller, Report, Retention, TopicName};
use serde::de::DeserializeOwned;
use slatedb::config::{
    CompactionWorkerOptions, CompactorOptions, GarbageCollectorDirectoryOptions,
    GarbageCollectorOptions, ScanOptions, Settings,
};
use slatedb::db_cache::moka::{MokaCache, MokaCacheOptions};
use slatedb::{CloseReason, Db, DbReadOps, WriteBatch};
use tokio::sync::{RwLock, watch};
use tokio_util::sync::CancellationToken;

use crate::error::Error;
use crate::storage::{LOG, Storage};

mod copy;
mod head;

pub(crate) use copy::copied;
pub(crate) use head::{Head, Owner};

/// How much of the log is kept in memory.
pub(crate) const HELD: u64 = 128 << 20;

/// How long the storage has to answer while the log is closed.
const CLOSING: Duration = Duration::from_secs(10);

/// The most events a page holds.
const PAGE: usize = 256;

/// The bytes of values at which a page ends.
const PAGE_BYTES: usize = 1 << 20;

/// Returns how SlateDB keeps a log that gets a few hundred events a day and fits in memory. Each of
/// its own defaults is for a busy one, and an idle one would ask its storage 10,000 times an hour.
fn settings(storage: &Storage) -> Settings {
    // A bucket is asked for what to delete once an hour. What is a day old is no longer read or
    // written by a process that stalled, which matters most on a folder: it cannot refuse the late
    // write of one.
    let day = Some(GarbageCollectorDirectoryOptions {
        interval: Some(Duration::from_secs(60 * 60)),
        min_age: Duration::from_secs(24 * 60 * 60),
        dry_run: false,
    });
    Settings {
        // An append is alone, so it is written at once and waits for no other.
        flush_interval: None,
        // How long another host that opened the log goes unnoticed where nothing is written.
        manifest_poll_interval: Duration::from_secs(60),
        // The tables are few, so whether to merge them is asked every ten minutes.
        compactor_options: Some(CompactorOptions {
            poll_interval: Duration::from_secs(10 * 60),
            worker: Some(CompactionWorkerOptions {
                compactions_poll_interval: Duration::from_secs(10 * 60),
                ..CompactionWorkerOptions::default()
            }),
            ..CompactorOptions::default()
        }),
        garbage_collector_options: Some(GarbageCollectorOptions {
            manifest_options: day,
            wal_options: day,
            compacted_options: day,
            compactions_options: day,
            // SlateDB warns that a fence deleted too early loses data, and there is one an opening.
            wal_fence_options: None,
            // Only for clones, of which there are none.
            detach_options: None,
            boundary_files_enabled: storage.is_conditional(),
            ..GarbageCollectorOptions::default()
        }),
        // A request that fails is made again until it is answered: an append waits out an outage,
        // where a bound would close the log.
        object_store_max_retries: None,
        ..Settings::default()
    }
}

/// Returns what is kept in memory: all of a log for years, as each copy reads all of it, and a
/// bucket elsewhere takes money for each byte.
fn cache() -> MokaCacheOptions {
    MokaCacheOptions {
        max_capacity: HELD,
        ..MokaCacheOptions::default()
    }
}

/// Returns how the log is scanned: by the mebibyte, where a request for each block of 4 KiB is
/// SlateDB's own way, and into the cache.
fn scanned() -> ScanOptions {
    ScanOptions {
        read_ahead_bytes: PAGE_BYTES,
        cache_blocks: true,
        ..ScanOptions::default()
    }
}

/// The folders that SlateDB writes to in a log's.
const FOLDERS: [&str; 4] = ["compacted", "compactions", "manifest", "wal"];

/// Returns the folder of the log `number`.
fn folder(number: u64) -> Location {
    Location::from_iter([LOG.to_owned(), number.to_string()])
}

/// Deletes each log of `storage` but `number`: what an unfinished restore left, and what a finished
/// one replaced.
pub(crate) async fn clean(storage: &Storage, number: u64) -> Result<(), Error> {
    let logs = storage
        .objects
        .list_with_delimiter(Some(&Location::from(LOG)))
        .await?;
    let others = logs.common_prefixes.into_iter();
    for other in others.filter(|other| *other != folder(number)) {
        for object in storage.list(&other).await? {
            storage.objects.delete(&object).await?;
        }
    }
    Ok(())
}

/// The events of the database.
pub(crate) struct Store {
    db: Db,
    /// The last position given: locked while a batch is written, and shared by the pages read
    /// between two.
    last: RwLock<u64>,
    /// The same, published after each batch.
    stored: watch::Sender<Position>,
    /// Told once the log is closed, whatever became of a batch that the storage did not answer.
    ended: CancellationToken,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("last", &*self.stored.borrow())
            .finish_non_exhaustive()
    }
}

type Pair = (Bytes, Bytes);

/// The keys that a batch sets, or removes.
type Batch = BTreeMap<Vec<u8>, Option<Vec<u8>>>;

fn under(kind: u8, topic: &TopicName) -> Vec<u8> {
    [&[kind], topic.to_string().as_bytes(), &[0]].concat()
}

fn event(topic: &TopicName, position: u64) -> Vec<u8> {
    [&under(b'e', topic)[..], &position.to_be_bytes()].concat()
}

fn newest(topic: &TopicName, key: Option<&str>) -> Vec<u8> {
    let mut at = under(b'n', topic);
    at.push(key.is_some().into());
    at.extend_from_slice(key.unwrap_or_default().as_bytes());
    at
}

fn stored(id: Id) -> Vec<u8> {
    [b"f", id.to_string().as_bytes()].concat()
}

fn named(id: Id, position: u64) -> Vec<u8> {
    [&stored(id)[..], &position.to_be_bytes()].concat()
}

fn opening(begun: u64) -> Vec<u8> {
    [b"o", &begun.to_be_bytes()[..]].concat()
}

/// Returns the first key after all that begin with `prefix`, whose last byte is less than 255.
fn past(mut prefix: Vec<u8>) -> Vec<u8> {
    *prefix.last_mut().expect("a prefix") += 1;
    prefix
}

fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, Error> {
    schema::decode(bytes).map_err(Error::Undecodable)
}

/// Adds to `batch` the event `record` of `topic`, as the newest of its key.
fn add(batch: &mut Batch, topic: &TopicName, record: &Record) {
    let position = u64::from(record.position);
    let newest_event = (position, record.value.is_some());
    batch.insert(
        newest(topic, record.key.as_deref()),
        Some(schema::encode(&newest_event)),
    );
    if let Some(file) = &record.file {
        // A log that is made from its copy knows its files by its events.
        batch.insert(stored(file.id), Some(schema::encode(file)));
        batch.insert(named(file.id, position), Some(Vec::new()));
    }
    batch.insert(event(topic, position), Some(schema::encode(record)));
}

/// Returns the pairs of `log` from `from` to before `to`: up to `count`, and until `bytes` of values.
async fn scan(
    log: &(impl DbReadOps + Sync),
    from: Vec<u8>,
    to: Vec<u8>,
    count: usize,
    bytes: usize,
) -> Result<Vec<Pair>, Error> {
    let mut found = log.scan_with_options(from..to, &scanned()).await?;
    let (mut pairs, mut held) = (Vec::new(), 0);
    while pairs.len() < count
        && held < bytes
        && let Some(pair) = found.next().await?
    {
        held += pair.value.len();
        pairs.push((pair.key, pair.value));
    }
    Ok(pairs)
}

/// Returns the last position given in `log`, or 0 if it gave none.
async fn last(log: &(impl DbReadOps + Sync)) -> Result<u64, Error> {
    let last = log.get(b"l").await?;
    let last: Option<u64> = last.map(|last| decode(&last)).transpose()?;
    Ok(last.unwrap_or_default())
}

impl Store {
    /// Opens the log `number` of `storage`, and makes an empty one, whose last position is 0, if there
    /// is none. Whoever has it open is shut out. [`Store::begin`] comes before the first event.
    /// Waits for a storage that does not answer.
    pub(crate) async fn open(storage: &Storage, number: u64) -> Result<Store, Error> {
        storage.make(&folder(number), &FOLDERS)?;
        let db = Db::builder(folder(number), Arc::clone(&storage.objects))
            .with_settings(settings(storage))
            .with_system_clock(storage.clock.clone())
            .with_db_cache(Arc::new(MokaCache::new_with_opts(cache())), 0)
            .build()
            .await?;
        let last = last(&db).await?;
        Ok(Store {
            db,
            last: RwLock::new(last),
            stored: watch::Sender::new(last.into()),
            ended: CancellationToken::new(),
        })
    }

    /// Has the positions go on from `time`. An error closes the log.
    pub(crate) async fn begin(&self, time: u64) -> Result<(), Error> {
        let mut last = self.last.write().await;
        // The position after the last may be of an append that was never answered, and stays its.
        let begun = time.max(*last + 1);
        let batch = Batch::from([(opening(begun), Some(schema::encode(&*last)))]);
        self.commit(&mut last, batch, begun).await
    }

    /// Returns a receiver of the position of the last event, or the one that positions go on from.
    pub(crate) fn stored(&self) -> watch::Receiver<Position> {
        self.stored.subscribe()
    }

    /// Returns why the log is closed, once it is: another process opened it, or SlateDB closed it
    /// after a failure that it cannot repair while it is open.
    pub(crate) async fn closed(&self) -> CloseReason {
        let mut status = self.db.subscribe();
        let closed = status.wait_for(|status| status.close_reason.is_some());
        let reason = closed.await.ok().and_then(|status| status.close_reason);
        reason.unwrap_or(CloseReason::Clean)
    }

    /// Closes the log, and moves what is in its write-ahead log to its tables, so that the next
    /// opening reads little. A storage that does not answer within [`CLOSING`] is left as it is. No
    /// batch succeeds after this returns.
    pub(crate) async fn close(&self) {
        if self.ended.is_cancelled() {
            return;
        }
        match tokio::time::timeout(CLOSING, self.db.close()).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!("the log is not closed in order: {}", Report::new(&error));
            }
            Err(_) => tracing::warn!("the storage does not answer as the log is closed"),
        }
        self.ended.cancel();
    }

    /// Returns once [`Store::close`] has.
    pub(crate) async fn ended(&self) {
        self.ended.cancelled().await;
    }

    /// Writes `batch`, after which `end` is the last position. Returns once it is in the storage. A
    /// batch that fails closes the log, as it may be there.
    async fn commit(&self, last: &mut u64, mut batch: Batch, end: u64) -> Result<(), Error> {
        batch.insert(b"l".to_vec(), Some(schema::encode(&end)));
        let mut written = WriteBatch::new();
        for (key, value) in batch {
            match value {
                Some(value) => written.put(key, value),
                None => written.delete(key),
            }
        }
        let written = async {
            // This returns once the batch is in memory, and the flush once it is stored.
            self.db.write(written).await?;
            self.db.flush().await
        };
        let written = tokio::select! {
            biased;
            written = written => written.map_err(Error::from),
            () = self.ended.cancelled() => Err(Error::Closed),
        };
        if let Err(error) = written {
            self.close().await;
            return Err(error);
        }
        *last = end;
        self.stored.send_replace(end.into());
        Ok(())
    }

    /// Returns the pairs from `from` to before `to`: up to `count`, and until `bytes` of values.
    async fn scan(
        &self,
        from: Vec<u8>,
        to: Vec<u8>,
        count: usize,
        bytes: usize,
    ) -> Result<Vec<Pair>, Error> {
        scan(&self.db, from, to, count, bytes).await
    }

    /// Returns the position of the newest event of `key`, and whether that has a value.
    async fn newest(
        &self,
        topic: &TopicName,
        key: Option<&str>,
    ) -> Result<Option<(u64, bool)>, Error> {
        let found = self.db.get(newest(topic, key)).await?;
        found.map(|found| decode(&found)).transpose()
    }

    /// Returns the position of the newest event of `key`, if that event has a value.
    async fn valued(
        &self,
        topic: &TopicName,
        key: Option<&str>,
    ) -> Result<Option<Position>, Error> {
        let newest = self.newest(topic, key).await?;
        Ok(newest.and_then(|(position, valued)| valued.then(|| position.into())))
    }

    /// Appends `puts` to `topic` by `by` at `time`, which `cause` caused, at the positions after
    /// the last. Returns the first of them. Each file that they name is one that is [kept](Store::keep).
    pub(crate) async fn append(
        &self,
        by: &Caller,
        time: u64,
        topic: &TopicName,
        puts: &[Put],
        cause: Option<Position>,
    ) -> Result<Position, Error> {
        let mut last = self.last.write().await;
        for file in puts.iter().filter_map(|put| put.file) {
            if self.kept(file.id).await? != Some(file) {
                return Err(Error::Unstored(file.id));
            }
        }
        let mut position = *last;
        let first = Position::from(position + 1);
        let mut batch = Batch::new();
        for put in puts {
            position += 1;
            let record = Record {
                position: position.into(),
                key: put.key.clone(),
                value: put.value.clone(),
                file: put.file,
                by: by.clone(),
                time,
                cause,
            };
            add(&mut batch, topic, &record);
        }
        let committed = self.commit(&mut last, batch, position).await;
        committed.map_err(|source| Error::Unknown {
            first,
            source: Box::new(source),
        })?;
        Ok(first)
    }

    /// Returns whether the log has the events of an append that began at `first` in an opening before
    /// this one, and which closed it.
    pub(crate) async fn has(&self, first: Position) -> Result<bool, Error> {
        let before = self.opened(first.into()).await?;
        Ok(before.is_some_and(|before| before >= first.into()))
    }

    /// Deletes what `retention` no longer keeps of each topic at `time`: each event but its key's
    /// newest, or each older than the topic's period and than every event before it. A key whose newest
    /// event that deletes, and which had a value, gets a removal by `by`. After an error some topics may
    /// be done.
    pub(crate) async fn retain(
        &self,
        by: &Caller,
        time: u64,
        topics: &BTreeMap<TopicName, Retention>,
    ) -> Result<(), Error> {
        for (topic, retention) in topics {
            let mut last = self.last.write().await;
            // The time from which events are kept, or `None` to keep each key's newest.
            let begins = match retention {
                Retention::Forever => continue,
                Retention::Compact => None,
                Retention::Period(seconds) => {
                    Some(time.saturating_sub(seconds.saturating_mul(1000)))
                }
            };
            let (mut batch, mut removed) = (Batch::new(), Vec::new());
            let mut from = under(b'e', topic);
            'topic: loop {
                let page = self
                    .scan(from, past(under(b'e', topic)), PAGE, PAGE_BYTES)
                    .await?;
                let Some((end, _)) = page.last() else {
                    break;
                };
                from = [&end[..], &[0]].concat();
                for (at, value) in page {
                    let old: Record = decode(&value)?;
                    if begins.is_some_and(|begins| old.time >= begins) {
                        break 'topic;
                    }
                    let newest_event = self.newest(topic, old.key.as_deref()).await?;
                    let is_newest =
                        newest_event.is_some_and(|(at, _)| at == u64::from(old.position));
                    if begins.is_none() && is_newest {
                        continue;
                    }
                    batch.insert(at.to_vec(), None);
                    if let Some(file) = old.file {
                        batch.insert(named(file.id, old.position.into()), None);
                    }
                    if is_newest {
                        batch.insert(newest(topic, old.key.as_deref()), None);
                        if old.value.is_some() {
                            removed.push(old.key);
                        }
                    }
                }
            }
            if batch.is_empty() {
                continue;
            }
            let mut end = *last;
            for key in removed {
                end += 1;
                let removal = Record {
                    position: end.into(),
                    key,
                    value: None,
                    file: None,
                    by: by.clone(),
                    time,
                    cause: None,
                };
                add(&mut batch, topic, &removal);
            }
            self.commit(&mut last, batch, end).await?;
        }
        Ok(())
    }

    /// Returns the next page of `topic`, or of its key `key` alone, from `start`.
    pub(crate) async fn page(
        &self,
        topic: &TopicName,
        key: Option<&str>,
        start: Start,
    ) -> Result<Page, Error> {
        let held = self.last.read().await;
        let last = *held;
        let after = match start {
            Start::All | Start::Newest => 0,
            Start::After(after) => after.into(),
        };
        if after > last || (after > 0 && self.is_elsewhere(after).await?) {
            return Err(Error::Elsewhere(after.into()));
        }
        let (mut events, mut bytes) = (Vec::<Record>::new(), 0);
        let mut from = event(topic, after + 1);
        loop {
            let page = self
                .scan(from, past(under(b'e', topic)), PAGE, PAGE_BYTES)
                .await?;
            let Some((end, _)) = page.last() else {
                return Ok(Page {
                    events,
                    next: last.into(),
                    last: true,
                });
            };
            from = [&end[..], &[0]].concat();
            for (_, value) in page {
                let event: Record = decode(&value)?;
                if key.is_some() && event.key.as_deref() != key {
                    continue;
                }
                if start == Start::Newest
                    && self.valued(topic, event.key.as_deref()).await? != Some(event.position)
                {
                    continue;
                }
                if events.len() == PAGE || bytes >= PAGE_BYTES {
                    let next = events.last().expect("a full page").position;
                    return Ok(Page {
                        events,
                        next,
                        last: false,
                    });
                }
                bytes += event.value.as_ref().map_or(0, Vec::len);
                events.push(event);
            }
        }
    }

    /// Returns whether `position` is between the last position before an opening and the one that
    /// the opening went on from, where this log gave none.
    async fn is_elsewhere(&self, position: u64) -> Result<bool, Error> {
        let before = self.opened(position + 1).await?;
        Ok(before.is_some_and(|before| before < position))
    }

    /// Returns the last position before the first opening that went on from `position` or later.
    async fn opened(&self, position: u64) -> Result<Option<u64>, Error> {
        let next = self.scan(opening(position), vec![b'o' + 1], 1, 1).await?;
        next.first().map(|(_, before)| decode(before)).transpose()
    }

    async fn record(&self, topic: &TopicName, position: Position) -> Result<Option<Record>, Error> {
        let found = self.db.get(event(topic, position.into())).await?;
        found.map(|found| decode(&found)).transpose()
    }

    /// Returns what the event of `topic` at `position` says of its file, if it is kept and has one.
    pub(crate) async fn file(
        &self,
        topic: &TopicName,
        position: Position,
    ) -> Result<Option<File>, Error> {
        Ok(self
            .record(topic, position)
            .await?
            .and_then(|event| event.file))
    }

    /// Keeps `file`, which is in the storage, so that an event may name it.
    pub(crate) async fn keep(&self, file: File) -> Result<(), Error> {
        let mut last = self.last.write().await;
        let batch = Batch::from([(stored(file.id), Some(schema::encode(&file)))]);
        let end = *last;
        self.commit(&mut last, batch, end).await
    }

    /// Returns the file `id`, if it is kept.
    pub(crate) async fn kept(&self, id: Id) -> Result<Option<File>, Error> {
        let found = self.db.get(stored(id)).await?;
        found.map(|found| decode(&found)).transpose()
    }

    /// Forgets each file that no event names and that was stored before `time`. Once it returns, no
    /// other process had opened the log when it was called.
    pub(crate) async fn forget(&self, time: u64) -> Result<(), Error> {
        let mut last = self.last.write().await;
        let mut unnamed = Vec::<Bytes>::new();
        let mut from = b"f".to_vec();
        loop {
            let page = self
                .scan(from, stored(Id(time, 0)), PAGE, PAGE_BYTES)
                .await?;
            let Some((end, _)) = page.last() else {
                break;
            };
            from = [&end[..], &[0]].concat();
            for (key, value) in page {
                // The names of a file come after it, and have no value.
                if !value.is_empty() {
                    unnamed.push(key);
                } else if unnamed.last().is_some_and(|file| key.starts_with(file)) {
                    unnamed.pop();
                }
            }
        }
        let batch = unnamed.into_iter().map(|key| (key.to_vec(), None));
        let end = *last;
        self.commit(&mut last, batch.collect(), end).await
    }
}
