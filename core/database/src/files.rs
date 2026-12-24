//! The files of events, each in an object of its own, `files/<id>`.
//!
//! A file is in the storage before the log keeps it, and the log takes an event only if it keeps the
//! file that the event names. A file that no event names is forgotten by the log once a week has
//! passed since it was stored, which its id says, and then deleted.

use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream::BoxStream;
use object_store::buffered::BufWriter;
use object_store::path::Path as Location;
use object_store::{GetOptions, GetRange, ObjectStore as _, ObjectStoreExt as _};
use schema::database::{File, Hash, Id};
use tokio::io::AsyncWriteExt as _;
use tokio::sync::RwLock;

use crate::error::Error;
use crate::storage::{FILES, Storage};
use crate::store::Store;

/// How long a file that no event names is kept: a week, in milliseconds.
const GRACE: u64 = 7 * 24 * 60 * 60 * 1000;

/// A file's bytes as a message carries them. They end with an error where the file is not whole.
pub(crate) type Contents = BoxStream<'static, schema::Result<Bytes>>;

/// The files in the storage.
#[derive(Debug)]
pub(crate) struct Files {
    storage: Storage,
    /// Shared by whoever has a file in the storage that the log is about to keep, and locked by the
    /// sweep.
    storing: RwLock<()>,
}

fn location(id: Id) -> Location {
    Location::from_iter([FILES.to_owned(), id.to_string()])
}

impl Files {
    pub(crate) fn new(storage: Storage) -> Result<Files, Error> {
        storage.make(&Location::from(FILES), &[])?;
        Ok(Files {
            storage,
            storing: RwLock::default(),
        })
    }

    /// Stores `contents` at `time`, for an event of `store` to name. One part of 10 MiB goes after the
    /// other, so that a slow line brings each in time.
    pub(crate) async fn store(
        &self,
        mut contents: Contents,
        time: u64,
        store: &Store,
    ) -> Result<File, Error> {
        let id = Id(time, getrandom::u64().expect("the system has randomness"));
        let objects = self.storage.objects.clone();
        let mut object = BufWriter::new(objects, location(id)).with_max_concurrency(1);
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
        let _storing = self.storing.read().await;
        object.shutdown().await.map_err(|source| {
            Error::Storage(object_store::Error::Generic {
                store: "storage",
                source: source.into(),
            })
        })?;
        let file = File {
            id,
            hash: Hash(hasher.finalize().into()),
            size: hasher.count(),
        };
        store.keep(file).await?;
        Ok(file)
    }

    /// Returns the bytes of `file` from the `start`th on, or `None` if it is not in the storage. A
    /// whole file is verified against its hash as it is read.
    pub(crate) async fn read(&self, file: File, start: u64) -> Result<Option<Contents>, Error> {
        let File { id, hash, size } = file;
        if start > size {
            return Err(Error::Past { start, size });
        }
        if start > 0 && start == size {
            return Ok(Some(futures::stream::empty().boxed()));
        }
        let range = (start > 0).then_some(GetRange::Offset(start));
        let how = GetOptions::new().with_range(range);
        let object = match self.storage.objects.get_opts(&location(id), how).await {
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

    /// Deletes each file that no event of `store` names at `time`, a week after it was stored, and what
    /// `store` does not keep.
    pub(crate) async fn sweep(&self, time: u64, store: &Store) -> Result<(), Error> {
        let _sweeping = self.storing.write().await;
        // Listed first: a process that opens the log after `forget` may store more.
        let objects = self.storage.list(&Location::from(FILES)).await?;
        store.forget(time.saturating_sub(GRACE)).await?;
        for at in objects {
            let id: Option<Id> = at.filename().and_then(|name| name.parse().ok());
            let is_kept = match id {
                Some(id) => store.kept(id).await?.is_some(),
                None => false,
            };
            if !is_kept {
                self.storage.objects.delete(&at).await?;
            }
        }
        Ok(())
    }
}
