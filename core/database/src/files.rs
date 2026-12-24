//! The files of events, each in the object `files/<hash>`, so that events with the same file share
//! it.
//!
//! A file is written to `files/staging/` while it is hashed, and takes its name before the event
//! that names it is appended. One that no event names is deleted once a day has passed: an append
//! may be about to name it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};

use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream::BoxStream;
use object_store::buffered::BufWriter;
use object_store::path::Path as Location;
use object_store::{GetOptions, GetRange, ObjectStore as _, ObjectStoreExt as _};
use schema::database::{File, Hash};
use tokio::io::AsyncWriteExt as _;
use tokio::sync::Mutex;

use crate::error::Error;
use crate::storage::{FILES, Storage};
use crate::store::Store;

/// How long a file that no event names is kept: a day, in milliseconds.
const GRACE: u64 = 24 * 60 * 60 * 1000;

const STAGING: &str = "staging";

/// A file's bytes as a message carries them. They end with an error where the file is not whole.
pub(crate) type Contents = BoxStream<'static, schema::Result<Bytes>>;

/// The files in the storage.
#[derive(Debug)]
pub(crate) struct Files {
    storage: Storage,
    /// What names the next file staged: the time at which this was opened, and a number.
    opened: u64,
    staged: AtomicU64,
    /// Each file that no event named at the last sweep, and when a sweep first found it so.
    /// Locked while a file takes its name and while files are deleted.
    unnamed: Mutex<BTreeMap<Hash, u64>>,
}

/// A file whose bytes are in the storage and which has no name yet.
#[derive(Debug)]
pub(crate) struct Staged {
    file: File,
    at: Location,
}

fn location(hash: &Hash) -> Location {
    Location::from_iter([FILES.to_owned(), hash.to_string()])
}

/// Returns a writer of the object `at` of `storage`, which is there once the writer is [`finished`]. It
/// sends one part of 10 MiB at a time, so that a slow line brings each in time, and holds two.
fn writer(storage: &Storage, at: Location) -> BufWriter {
    BufWriter::new(storage.objects.clone(), at).with_max_concurrency(1)
}

async fn finished(mut object: BufWriter) -> Result<(), Error> {
    let written = object.shutdown().await;
    written.map_err(|source| {
        Error::Storage(object_store::Error::Generic {
            store: "storage",
            source: source.into(),
        })
    })
}

impl Files {
    /// Returns the files in `storage`, opened at `time`.
    ///
    /// # Errors
    ///
    /// Returns the disk's error, where the storage is a folder.
    pub(crate) fn new(storage: Storage, time: u64) -> Result<Files, Error> {
        storage.make(&Location::from(FILES), &[STAGING])?;
        Ok(Files {
            storage,
            opened: time,
            staged: AtomicU64::new(0),
            unnamed: Mutex::default(),
        })
    }

    /// Writes `contents` to the storage, and returns the file they are.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Incomplete`] if `contents` end with an error, and the storage's error.
    pub(crate) async fn stage(&self, mut contents: Contents) -> Result<Staged, Error> {
        let number = self.staged.fetch_add(1, Ordering::Relaxed);
        let name = format!("{}-{number}", self.opened);
        let at = Location::from_iter([FILES, STAGING, &name]);
        let mut object = writer(&self.storage, at.clone());
        let mut hasher = blake3::Hasher::new();
        while let Some(chunk) = contents.next().await {
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(error) => {
                    object.abort().await?;
                    return Err(Error::Incomplete(error));
                }
            };
            hasher.update(&chunk);
            object.put(chunk).await?;
        }
        finished(object).await?;
        let file = File {
            hash: Hash(hasher.finalize().into()),
            size: hasher.count(),
        };
        Ok(Staged { file, at })
    }

    /// Names `staged` by its hash, for an event about to be appended, and returns what the event
    /// says of it.
    ///
    /// # Errors
    ///
    /// Returns the storage's error.
    pub(crate) async fn keep(&self, staged: Staged) -> Result<File, Error> {
        let mut unnamed = self.unnamed.lock().await;
        let named = location(&staged.file.hash);
        let objects = &self.storage.objects;
        // A file that is there stays: a bucket takes about one write a second to one name.
        match objects.head(&named).await {
            Ok(_) => objects.delete(&staged.at).await?,
            Err(object_store::Error::NotFound { .. }) => objects.rename(&staged.at, &named).await?,
            Err(error) => return Err(error.into()),
        }
        unnamed.remove(&staged.file.hash);
        Ok(staged.file)
    }

    /// Returns the bytes of `file` from the `start`th on, or `None` if it is not in the storage. A
    /// whole file is verified against its hash as it is read.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Past`] where the file ends before `start`, and the storage's error.
    pub(crate) async fn read(&self, file: File, start: u64) -> Result<Option<Contents>, Error> {
        let File { hash, size } = file;
        if start > size {
            return Err(Error::Past { start, size });
        }
        if start > 0 && start == size {
            return Ok(Some(futures::stream::empty().boxed()));
        }
        let range = (start > 0).then_some(GetRange::Offset(start));
        let how = GetOptions::new().with_range(range);
        let object = match self.storage.objects.get_opts(&location(&hash), how).await {
            Ok(object) => object.into_stream(),
            Err(object_store::Error::NotFound { .. }) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let reading = (object, (start == 0).then(blake3::Hasher::new));
        let chunks =
            futures::stream::try_unfold(reading, move |(mut object, mut hasher)| async move {
                if let Some(chunk) = object.next().await {
                    let chunk = chunk.map_err(Error::Storage)?;
                    if let Some(hasher) = &mut hasher {
                        hasher.update(&chunk);
                    }
                    return Ok(Some((chunk, (object, hasher))));
                }
                if hasher.is_none_or(|hasher| Hash(hasher.finalize().into()) == hash) {
                    return Ok(None);
                }
                Err(schema::Error::Reject(format!("the file {hash} is damaged")))
            });
        Ok(Some(chunks.boxed()))
    }

    /// Writes each file that `to` does not have to it.
    ///
    /// # Errors
    ///
    /// Returns the errors of both storages. What is in `to` by then is whole.
    pub(crate) async fn carry(&self, to: &Storage) -> Result<(), Error> {
        let files = Location::from(FILES);
        to.make(&files, &[])?;
        let there = BTreeSet::from_iter(to.list(&files).await?);
        for at in self.storage.list(&files).await? {
            let is_file = at
                .filename()
                .is_some_and(|name| name.parse::<Hash>().is_ok());
            if !is_file || there.contains(&at) {
                continue;
            }
            let mut bytes = self.storage.objects.get(&at).await?.into_stream();
            let mut object = writer(to, at);
            while let Some(chunk) = bytes.next().await {
                object.put(chunk?).await?;
            }
            finished(object).await?;
        }
        Ok(())
    }

    /// Deletes each file that no event of `store` has named since a sweep a day before `time`, and
    /// each that an earlier process staged and never named.
    ///
    /// # Errors
    ///
    /// Returns the errors of the storage and of SlateDB.
    pub(crate) async fn sweep(&self, time: u64, store: &Store) -> Result<(), Error> {
        let mut unnamed = self.unnamed.lock().await;
        let mut found = BTreeMap::new();
        let ours = format!("{}-", self.opened);
        for at in self.storage.list(&Location::from(FILES)).await? {
            let name = at.filename().unwrap_or_default();
            let Ok(hash) = name.parse::<Hash>() else {
                if !name.starts_with(&ours) {
                    self.storage.objects.delete(&at).await?;
                }
                continue;
            };
            if store.names(&hash).await? {
                continue;
            }
            let since = unnamed.get(&hash).copied().unwrap_or(time);
            if since.saturating_add(GRACE) < time {
                self.storage.objects.delete(&at).await?;
            } else {
                found.insert(hash, since);
            }
        }
        *unnamed = found;
        Ok(())
    }
}
