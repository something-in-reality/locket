//! Where a member keeps bodies, through `object_store`: the locket's bucket when the declaration
//! names one, which the primary writes and every member reads, and otherwise each member's own
//! disk, the directory `bodies` in the instance's directory.
//!
//! A body is written to `staging/<host>/<n>` while it is hashed, then moved to `bodies/<hash>`
//! once the store holds it. A body the store no longer holds is deleted ([`Bodies::sweep`]). Moving
//! a body into place and deleting one are each done under [`Bodies::lock`], with the store's state
//! read under it, so that a body the store keeps again is never deleted.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bytes::BytesMut;
use futures::{StreamExt as _, TryStreamExt as _};
use object_store::local::LocalFileSystem;
use object_store::path::Path;
use object_store::{ObjectStore, ObjectStoreExt as _, PutPayload, WriteMultipart};
use parking_lot::Mutex;
use schema::Name;
use schema::database::{Body, Hash};
use schema::declaration::Declaration;
use tokio::sync::watch;

use kernel::Handle;

use crate::client::Contents;
use crate::error::{Error, Refused, Result};
use crate::store::Store;

/// The size of each part of a multipart upload, and the most a body is buffered before one.
const PART: usize = 8 << 20;

/// The number of parts of a body uploading at which its next chunk waits for one to be stored.
const PARTS: usize = 2;

/// Where the members of an instance keep bodies. An instance has one, which each member it runs
/// uses in turn, so the bodies two members stage never share a staging file, and moving one into
/// place or deleting one is ordered across them.
pub(crate) struct Bodies {
    host: Name,
    /// The member's disk, where the declaration names no bucket.
    disk: Mutex<Disk>,
    /// The store of the last bucket the declaration named, by its URL.
    bucket: Mutex<Option<(String, Arc<dyn ObjectStore>)>>,
    /// The number of the next staged body.
    staged: AtomicU64,
    /// Locked while a body is moved into place or deleted.
    moving: tokio::sync::Mutex<()>,
}

/// A member's disk: a directory, opened as it is first used, or a store in its place.
pub(crate) enum Disk {
    Directory(PathBuf),
    Store(Arc<dyn ObjectStore>),
}

/// The store a declaration keeps bodies in.
#[derive(Clone)]
pub(crate) struct Place {
    pub(crate) store: Arc<dyn ObjectStore>,
    /// Whether every member shares the store: the bucket.
    pub(crate) shared: bool,
}

/// A body written to staging and hashed.
#[derive(Debug)]
pub(crate) struct Staged {
    pub(crate) body: Body,
    path: Path,
}

/// Returns the path of the body `hash`.
fn path(hash: &Hash) -> Path {
    Path::from(format!("bodies/{hash}"))
}

impl Bodies {
    /// Returns the bodies of the member on `host`, kept on `disk` unless the declaration names a
    /// bucket.
    pub(crate) fn new(host: Name, disk: Disk) -> Bodies {
        Bodies {
            host,
            disk: Mutex::new(disk),
            bucket: Mutex::new(None),
            staged: AtomicU64::new(0),
            moving: tokio::sync::Mutex::new(()),
        }
    }

    /// Returns where `declaration` keeps bodies: a bucket is reached through `kernel`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`] for a bucket `object_store` cannot reach, and for a disk whose
    /// directory cannot be created or opened.
    pub(crate) fn place(&self, declaration: &Declaration, kernel: &Handle) -> Result<Place> {
        let Some(bucket) = &declaration.bucket else {
            return Ok(Place {
                store: self.disk()?,
                shared: false,
            });
        };
        let mut cached = self.bucket.lock();
        if let Some((url, store)) = &*cached
            && *url == bucket.url
        {
            return Ok(Place {
                store: Arc::clone(store),
                shared: true,
            });
        }
        let store = crate::bucket::store(bucket, &self.host, kernel.clone())?;
        *cached = Some((bucket.url.clone(), Arc::clone(&store)));
        Ok(Place {
            store,
            shared: true,
        })
    }

    /// Returns the member's disk, opening its directory, which it creates, on first use. Each body
    /// is on disk before the write that stores it returns, as each event is.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`] if the directory cannot be created or opened.
    fn disk(&self) -> Result<Arc<dyn ObjectStore>> {
        let mut disk = self.disk.lock();
        let directory = match &*disk {
            Disk::Store(store) => return Ok(Arc::clone(store)),
            Disk::Directory(directory) => directory.clone(),
        };
        crate::blocking(|| std::fs::create_dir_all(&directory))?;
        let store = LocalFileSystem::new_with_prefix(&directory)?.with_fsync(true);
        let store: Arc<dyn ObjectStore> = Arc::new(store);
        *disk = Disk::Store(Arc::clone(&store));
        Ok(store)
    }

    /// Returns the staging directory of this member.
    fn staging(&self) -> Path {
        Path::from(format!("staging/{}", self.host))
    }

    /// Deletes what this member staged before it started.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) async fn clear(&self, place: &Place) -> Result<()> {
        let staging = self.staging();
        let staged: Vec<Path> = place
            .store
            .list(Some(&staging))
            .map_ok(|meta| meta.location)
            .try_collect()
            .await
            .map_err(Error::from)?;
        for path in staged {
            place.store.delete(&path).await.map_err(Error::from)?;
        }
        Ok(())
    }

    /// Writes `contents` to staging in `place` while hashing it, and returns its body. A body of
    /// more than [`PART`] is uploaded in parts: each chunk is written once fewer than [`PARTS`]
    /// parts are uploading, and after the last chunk, `stored` is notified as each part still
    /// uploading is stored.
    ///
    /// # Errors
    ///
    /// Returns [`Refused::Body`] with the writer's error if the contents end incomplete, and the
    /// store's failure.
    pub(crate) async fn stage(
        &self,
        place: &Place,
        mut contents: Contents,
        stored: &watch::Sender<()>,
    ) -> Result<Staged> {
        let number = self.staged.fetch_add(1, Ordering::Relaxed);
        let path = Path::from(format!("{}/{number}", self.staging()));
        let mut hasher = blake3::Hasher::new();
        let mut size = 0u64;
        let mut buffered = BytesMut::new();
        let mut upload: Option<WriteMultipart> = None;
        while let Some(chunk) = contents.next().await {
            let chunk = chunk.map_err(Refused::Body)?;
            hasher.update(&chunk);
            size += u64::try_from(chunk.len()).expect("a chunk fits in memory");
            match &mut upload {
                Some(upload) => {
                    upload.wait_for_capacity(PARTS).await.map_err(Error::from)?;
                    upload.write(&chunk);
                }
                None => {
                    buffered.extend_from_slice(&chunk);
                    if buffered.len() >= PART {
                        let started = place
                            .store
                            .put_multipart(&path)
                            .await
                            .map_err(Error::from)?;
                        let mut started = WriteMultipart::new_with_chunk_size(started, PART);
                        started.write(&buffered);
                        buffered.clear();
                        upload = Some(started);
                    }
                }
            }
        }
        match upload {
            Some(mut upload) => {
                for in_flight in (1..=PARTS).rev() {
                    upload
                        .wait_for_capacity(in_flight)
                        .await
                        .map_err(Error::from)?;
                    stored.send_replace(());
                }
                drop(upload.finish().await.map_err(Error::from)?);
            }
            None => {
                let payload = PutPayload::from(buffered.freeze());
                drop(place.store.put(&path, payload).await.map_err(Error::from)?);
            }
        }
        let body = Body {
            hash: Hash::from(hasher.finalize()),
            size,
        };
        Ok(Staged { body, path })
    }

    /// Returns the guard under which a body is moved into place or deleted: holding it, a caller
    /// that holds the body in the store and then moves it into place cannot have it deleted by a
    /// sweep that read the store before.
    pub(crate) async fn lock(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.moving.lock().await
    }

    /// Moves `staged` to its name in `place`, under the guard of [`Bodies::lock`].
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) async fn promote(
        place: &Place,
        staged: &Staged,
        _moving: &tokio::sync::MutexGuard<'_, ()>,
    ) -> Result<()> {
        let to = path(&staged.body.hash);
        place
            .store
            .rename(&staged.path, &to)
            .await
            .map_err(Error::from)
    }

    /// Returns whether `place` keeps the body `hash`.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) async fn contains(place: &Place, hash: &Hash) -> Result<bool> {
        match place.store.head(&path(hash)).await {
            Ok(_) => Ok(true),
            Err(object_store::Error::NotFound { .. }) => Ok(false),
            Err(error) => Err(Error::from(error)),
        }
    }

    /// Returns the body `hash` kept in `place`, verified against the hash as it is read: the
    /// stream ends with [`schema::Error::Reject`] where its bytes do not match.
    ///
    /// # Errors
    ///
    /// Returns the store's failure to begin the read.
    pub(crate) async fn read(place: &Place, hash: Hash) -> Result<Contents> {
        let read = place.store.get(&path(&hash)).await.map_err(Error::from)?;
        let bytes = read
            .into_stream()
            .map_err(|error| schema::Error::Retry(error.to_string()));
        Ok(verified(bytes.boxed(), hash))
    }

    /// Writes the body `hash`, whose bytes are `contents`, to `place`, verified against its hash
    /// first.
    ///
    /// # Errors
    ///
    /// Returns [`Refused::Body`] if the contents end incomplete or do not match the hash, and the
    /// store's failure.
    pub(crate) async fn keep(&self, place: &Place, hash: Hash, contents: Contents) -> Result<()> {
        let staged = self
            .stage(place, contents, &watch::Sender::default())
            .await?;
        if staged.body.hash != hash {
            drop(place.store.delete(&staged.path).await);
            let mismatch = format!("body {} does not match its hash {hash}", staged.body.hash);
            return Err(Refused::Body(schema::Error::Reject(mismatch)).into());
        }
        let moving = self.lock().await;
        Bodies::promote(place, &staged, &moving).await
    }

    /// Returns the path of each body in `place`.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) async fn list(place: &Place) -> Result<Vec<Path>> {
        let listed = place.store.list(Some(&Path::from("bodies")));
        let listed = listed.map_ok(|meta| meta.location).try_collect();
        listed.await.map_err(Error::from)
    }

    /// Deletes each body of `kept`, paths that [`Bodies::list`] returned of `place`, that `store`
    /// does not hold.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) async fn sweep(&self, place: &Place, kept: Vec<Path>, store: &Store) -> Result<()> {
        for kept in kept {
            let parts: Vec<_> = kept.parts().collect();
            let [_, hash] = &parts[..] else {
                continue;
            };
            let Ok(hash) = hash.as_ref().parse::<Hash>() else {
                continue;
            };
            let _moving = self.lock().await;
            if !crate::blocking(|| store.holds(&hash))? {
                place.store.delete(&kept).await.map_err(Error::from)?;
            }
        }
        Ok(())
    }
}

/// Returns `bytes`, which end with [`schema::Error::Reject`] where they do not hash to `hash`.
pub(crate) fn verified(bytes: Contents, hash: Hash) -> Contents {
    let checked = futures::stream::unfold(
        Some((bytes, blake3::Hasher::new())),
        move |state| async move {
            let (mut bytes, mut hasher) = state?;
            match bytes.next().await {
                Some(Ok(chunk)) => {
                    hasher.update(&chunk);
                    Some((Ok(chunk), Some((bytes, hasher))))
                }
                Some(Err(error)) => Some((Err(error), None)),
                None if Hash::from(hasher.finalize()) == hash => None,
                None => {
                    let mismatch = format!("body does not match its hash {hash}");
                    Some((Err(schema::Error::Reject(mismatch)), None))
                }
            }
        },
    );
    checked.boxed()
}

#[cfg(test)]
mod tests {
    use std::task::Poll;
    use std::time::Duration;

    use bytes::Bytes;
    use object_store::memory::InMemory;
    use object_store::throttle::{ThrottleConfig, ThrottledStore};
    use tokio::time::Instant;

    use super::*;

    /// Returns the bytes of `contents`, and how they ended.
    async fn drained(mut contents: Contents) -> (Vec<u8>, schema::Result<()>) {
        let mut bytes = Vec::new();
        while let Some(chunk) = contents.next().await {
            match chunk {
                Ok(chunk) => bytes.extend_from_slice(&chunk),
                Err(error) => return (bytes, Err(error)),
            }
        }
        (bytes, Ok(()))
    }

    fn contents(bytes: &'static [u8]) -> Contents {
        futures::stream::iter([Ok(Bytes::from_static(bytes))]).boxed()
    }

    #[tokio::test]
    async fn a_body_is_staged_named_by_its_hash_and_read_back_verified() {
        let disk = Arc::new(InMemory::new());
        let bodies = Bodies::new(Name::from_static("cloud"), Disk::Store(disk.clone()));
        let place = Place {
            store: disk.clone(),
            shared: false,
        };
        let staged = bodies
            .stage(&place, contents(b"body"), &watch::Sender::default())
            .await
            .expect("staged");
        assert_eq!(
            staged.body,
            Body {
                hash: Hash::of(b"body"),
                size: 4
            }
        );
        let moving = bodies.lock().await;
        Bodies::promote(&place, &staged, &moving)
            .await
            .expect("promoted");
        drop(moving);
        let hash = staged.body.hash;
        assert!(Bodies::contains(&place, &hash).await.expect("listed"));
        let read = Bodies::read(&place, hash).await.expect("read");
        assert_eq!(drained(read).await, (b"body".to_vec(), Ok(())));
        let corrupted = PutPayload::from(Bytes::from_static(b"boda"));
        disk.put(&path(&hash), corrupted).await.expect("written");
        let read = Bodies::read(&place, hash).await.expect("read");
        let (bytes, ended) = drained(read).await;
        assert_eq!(bytes, b"boda");
        assert!(matches!(ended, Err(schema::Error::Reject(_))));
        bodies.clear(&place).await.expect("cleared");
    }

    #[tokio::test(start_paused = true)]
    async fn after_its_last_chunk_a_body_reports_a_part_stored_before_a_minute_passes() {
        let slow = ThrottleConfig {
            wait_put_per_call: Duration::from_secs(40),
            ..ThrottleConfig::default()
        };
        let store = Arc::new(ThrottledStore::new(InMemory::new(), slow));
        let bodies = Bodies::new(Name::from_static("cloud"), Disk::Store(store.clone()));
        let place = Place {
            store,
            shared: false,
        };
        let ended = Arc::new(Mutex::new(None));
        let ending = Arc::clone(&ended);
        let chunks = [PART, PART + 1].map(|size| Ok(Bytes::from(vec![0; size])));
        let contents = (futures::stream::iter(chunks))
            .chain(futures::stream::poll_fn(move |_| {
                *ending.lock() = Some(Instant::now());
                Poll::Ready(None)
            }))
            .boxed();
        let (stored, mut storing) = watch::channel(());
        let staging = bodies.stage(&place, contents, &stored);
        tokio::pin!(staging);
        let mut marks = Vec::new();
        let staged = loop {
            tokio::select! {
                staged = &mut staging => break staged,
                Ok(()) = storing.changed() => marks.push(Instant::now()),
            }
        };
        staged.expect("staged");
        let ended = ended.lock().expect("the contents ended");
        marks.retain(|mark| *mark >= ended);
        let marks = [vec![ended], marks, vec![Instant::now()]].concat();
        let longest = marks.windows(2).map(|two| two[1] - two[0]).max();
        assert!(marks[marks.len() - 1] - ended > Duration::from_secs(60));
        assert!(longest < Some(Duration::from_secs(60)), "{longest:?}");
    }

    #[tokio::test]
    async fn a_sweep_deletes_each_body_the_store_does_not_hold() {
        let directory = tempfile::tempdir().expect("a directory");
        let store = Store::open(directory.path()).expect("the store opens");
        let (kept, other) = (Hash::of(b"body"), Hash::of(b"other"));
        store.hold(0, &[kept]).expect("kept");
        let disk = Arc::new(InMemory::new());
        let bodies = Bodies::new(Name::from_static("cloud"), Disk::Store(disk.clone()));
        let place = Place {
            store: disk.clone(),
            shared: false,
        };
        for hash in [kept, other] {
            disk.put(&path(&hash), PutPayload::from_static(b"body"))
                .await
                .expect("kept");
        }
        let listed = Bodies::list(&place).await.expect("listed");
        bodies.sweep(&place, listed, &store).await.expect("swept");
        assert!(Bodies::contains(&place, &kept).await.expect("listed"));
        assert!(!Bodies::contains(&place, &other).await.expect("listed"));
    }
}
