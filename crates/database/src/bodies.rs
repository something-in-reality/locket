//! Where a member keeps bodies, through `object_store`: the locket's bucket when the declaration
//! names one, which every member shares, and otherwise the member's own disk.
//!
//! A body is written to `staging/<host>/<n>` while it is hashed, then moved to
//! `bodies/<hash>/<generation>` once a hold has given it a generation. A generation is the index
//! of the Raft entry that held the body, so its name is never reused: once the store's state no
//! longer holds a body under a generation, that object is dead, and any member may delete it at
//! any time ([`Bodies::sweep`]).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bytes::BytesMut;
use futures::{StreamExt as _, TryStreamExt as _};
use object_store::path::Path;
use object_store::{ObjectStore, ObjectStoreExt as _, PutPayload, WriteMultipart};
use parking_lot::Mutex;
use schema::Name;
use schema::database::{Body, Hash};
use schema::declaration::Declaration;

use crate::Kernel;
use crate::client::Contents;
use crate::error::{Error, Result};
use crate::store::Store;

/// The size of each part of a multipart upload, and the most a body is buffered before one.
const PART: usize = 8 << 20;

/// Where a member keeps bodies.
pub(crate) struct Bodies {
    host: Name,
    disk: Arc<dyn ObjectStore>,
    kernel: Arc<dyn Kernel>,
    /// The store of the last bucket the declaration named, by its URL.
    bucket: Mutex<Option<(String, Arc<dyn ObjectStore>)>>,
    /// The number of the next staged body.
    staged: AtomicU64,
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

/// Returns the path of the body `hash` held under `generation`.
fn path(hash: &Hash, generation: u64) -> Path {
    Path::from(format!("bodies/{hash}/{generation}"))
}

impl Bodies {
    /// Returns the bodies of the member on `host`, kept on `disk` unless the declaration names a
    /// bucket, which is reached through `kernel`.
    pub(crate) fn new(host: Name, disk: Arc<dyn ObjectStore>, kernel: Arc<dyn Kernel>) -> Bodies {
        Bodies {
            host,
            disk,
            kernel,
            bucket: Mutex::new(None),
            staged: AtomicU64::new(0),
        }
    }

    /// Returns where `declaration` keeps bodies.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] for a bucket `object_store` cannot reach.
    pub(crate) fn place(&self, declaration: &Declaration) -> Result<Place> {
        let Some(bucket) = &declaration.bucket else {
            return Ok(Place {
                store: Arc::clone(&self.disk),
                shared: false,
            });
        };
        let mut held = self.bucket.lock();
        if let Some((url, store)) = &*held
            && *url == bucket.url
        {
            return Ok(Place {
                store: Arc::clone(store),
                shared: true,
            });
        }
        let store = crate::bucket::store(bucket, Arc::clone(&self.kernel))?;
        *held = Some((bucket.url.clone(), Arc::clone(&store)));
        Ok(Place {
            store,
            shared: true,
        })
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
            .map_err(failed)?;
        for path in staged {
            place.store.delete(&path).await.map_err(failed)?;
        }
        Ok(())
    }

    /// Writes `contents` to staging in `place` while hashing it, and returns its body.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Body`] with the writer's error if the contents end incomplete, and the
    /// store's failure.
    pub(crate) async fn stage(&self, place: &Place, mut contents: Contents) -> Result<Staged> {
        let number = self.staged.fetch_add(1, Ordering::Relaxed);
        let path = Path::from(format!("{}/{number}", self.staging()));
        let mut hasher = blake3::Hasher::new();
        let mut size = 0u64;
        let mut buffered = BytesMut::new();
        let mut upload: Option<WriteMultipart> = None;
        while let Some(chunk) = contents.next().await {
            let chunk = chunk.map_err(Error::Body)?;
            hasher.update(&chunk);
            size += u64::try_from(chunk.len()).expect("a chunk fits in memory");
            match &mut upload {
                Some(upload) => {
                    upload.wait_for_capacity(2).await.map_err(failed)?;
                    upload.write(&chunk);
                }
                None => {
                    buffered.extend_from_slice(&chunk);
                    if buffered.len() >= PART {
                        let started = place.store.put_multipart(&path).await.map_err(failed)?;
                        let mut started = WriteMultipart::new_with_chunk_size(started, PART);
                        started.write(&buffered);
                        buffered.clear();
                        upload = Some(started);
                    }
                }
            }
        }
        match upload {
            Some(upload) => drop(upload.finish().await.map_err(failed)?),
            None => {
                let payload = PutPayload::from(buffered.freeze());
                drop(place.store.put(&path, payload).await.map_err(failed)?);
            }
        }
        let body = Body {
            hash: Hash::from(hasher.finalize()),
            size,
        };
        Ok(Staged { body, path })
    }

    /// Moves `staged` to its name under `generation` in `place`.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) async fn promote(
        &self,
        place: &Place,
        staged: &Staged,
        generation: u64,
    ) -> Result<()> {
        let to = path(&staged.body.hash, generation);
        place.store.rename(&staged.path, &to).await.map_err(failed)
    }

    /// Returns whether `place` keeps the body `hash` under `generation`.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) async fn contains(place: &Place, hash: &Hash, generation: u64) -> Result<bool> {
        match place.store.head(&path(hash, generation)).await {
            Ok(_) => Ok(true),
            Err(object_store::Error::NotFound { .. }) => Ok(false),
            Err(error) => Err(failed(error)),
        }
    }

    /// Returns the body `hash` kept in `place` under `generation`, verified against the hash as it
    /// is read: the stream ends with [`schema::Error::Reject`] where its bytes do not match.
    ///
    /// # Errors
    ///
    /// Returns the store's failure to begin the read.
    pub(crate) async fn read(place: &Place, hash: Hash, generation: u64) -> Result<Contents> {
        let read = place
            .store
            .get(&path(&hash, generation))
            .await
            .map_err(failed)?;
        let bytes = read
            .into_stream()
            .map_err(|error| schema::Error::Retry(error.to_string()));
        Ok(verified(bytes.boxed(), hash))
    }

    /// Writes the body `body`, whose bytes are `contents`, to `place` under `generation`,
    /// verified against its hash first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Body`] if the contents end incomplete or do not match the hash, and the
    /// store's failure.
    pub(crate) async fn keep(
        &self,
        place: &Place,
        hash: Hash,
        generation: u64,
        contents: Contents,
    ) -> Result<()> {
        let staged = self.stage(place, contents).await?;
        if staged.body.hash != hash {
            drop(place.store.delete(&staged.path).await);
            let mismatch = format!("body {} does not match its hash {hash}", staged.body.hash);
            return Err(Error::Body(schema::Error::Reject(mismatch)));
        }
        self.promote(place, &staged, generation).await
    }

    /// Deletes each body in `place` that `store` no longer holds under the generation its name
    /// states, where the store has applied the entry of that generation.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) async fn sweep(place: &Place, store: &Store, applied: u64) -> Result<()> {
        let kept: Vec<Path> = place
            .store
            .list(Some(&Path::from("bodies")))
            .map_ok(|meta| meta.location)
            .try_collect()
            .await
            .map_err(failed)?;
        for kept in kept {
            let parts: Vec<_> = kept.parts().collect();
            let [_, hash, generation] = &parts[..] else {
                continue;
            };
            let (Ok(hash), Ok(generation)) = (
                hash.as_ref().parse::<Hash>(),
                generation.as_ref().parse::<u64>(),
            ) else {
                continue;
            };
            let live = crate::blocking(|| store.generation(&hash))?;
            if generation <= applied && live != Some(generation) {
                place.store.delete(&kept).await.map_err(failed)?;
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

/// Returns the store's failure as the database's.
fn failed(error: object_store::Error) -> Error {
    Error::Store(std::io::Error::other(error))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use bytes::Bytes;
    use futures::future::BoxFuture;
    use object_store::memory::InMemory;
    use openraft::impls::leader_id_adv::LeaderId;
    use schema::Principal;

    use super::*;
    use crate::raft::LogId;
    use crate::store::{Applied, Command};

    /// A kernel that answers nothing: a member whose bodies are on its disk needs none of it.
    struct Nothing;

    impl Kernel for Nothing {
        fn request(
            &self,
            _: &Name,
            _: &'static str,
            _: net::Message,
        ) -> BoxFuture<'static, schema::Result<net::Message>> {
            Box::pin(async { Err(schema::Error::Retry("unreached".into())) })
        }

        fn now(&self) -> std::time::Duration {
            std::time::Duration::ZERO
        }

        fn token(&self, _: &str) -> schema::Result<String> {
            Err(schema::Error::Reject("no tokens".into()))
        }

        fn http(
            &self,
            _: object_store::client::HttpRequest,
        ) -> BoxFuture<
            'static,
            Result<object_store::client::HttpResponse, object_store::client::HttpError>,
        > {
            unreachable!("a disk sends no request")
        }
    }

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
        let bodies = Bodies::new(Name::from_static("cloud"), disk.clone(), Arc::new(Nothing));
        let place = Place {
            store: disk.clone(),
            shared: false,
        };
        let staged = bodies
            .stage(&place, contents(b"body"))
            .await
            .expect("staged");
        assert_eq!(
            staged.body,
            Body {
                hash: Hash::of(b"body"),
                size: 4
            }
        );
        bodies.promote(&place, &staged, 3).await.expect("promoted");
        assert!(
            Bodies::contains(&place, &staged.body.hash, 3)
                .await
                .expect("listed")
        );
        let read = Bodies::read(&place, staged.body.hash, 3)
            .await
            .expect("read");
        assert_eq!(drained(read).await, (b"body".to_vec(), Ok(())));
        let corrupted = PutPayload::from(Bytes::from_static(b"boda"));
        disk.put(&path(&staged.body.hash, 3), corrupted)
            .await
            .expect("written");
        let read = Bodies::read(&place, staged.body.hash, 3)
            .await
            .expect("read");
        let (bytes, ended) = drained(read).await;
        assert_eq!(bytes, b"boda");
        assert!(matches!(ended, Err(schema::Error::Reject(_))));
        bodies.clear(&place).await.expect("cleared");
    }

    #[tokio::test]
    async fn a_sweep_deletes_each_generation_the_store_no_longer_holds() {
        let directory = tempfile::tempdir().expect("a directory");
        let store = Store::open(directory.path(), 7).expect("the store opens");
        let id = |index| {
            LogId::new(
                LeaderId {
                    term: 1,
                    node_id: 7,
                },
                index,
            )
        };
        let hash = Hash::of(b"body");
        let held = store.apply(
            &id(1),
            &Command::Hold {
                time: 0,
                hashes: vec![hash],
            },
        );
        assert_eq!(held.expect("held").0, Applied::Held(vec![1]));
        let disk = Arc::new(InMemory::new());
        let place = Place {
            store: disk.clone(),
            shared: false,
        };
        for generation in [1, 2, 9] {
            disk.put(&path(&hash, generation), PutPayload::from_static(b"body"))
                .await
                .expect("kept");
        }
        Bodies::sweep(&place, &store, 3).await.expect("swept");
        let left = |generation| Bodies::contains(&place, &hash, generation);
        let left = (
            left(1).await.expect("listed"),
            left(2).await.expect("listed"),
            left(9).await.expect("listed"),
        );
        assert_eq!(
            left,
            (true, false, true),
            "a generation not yet applied is kept"
        );
        let forgotten = Command::Retain {
            author: Principal::Operator,
            time: crate::store::GRACE + 1,
            topics: BTreeMap::new(),
        };
        store.apply(&id(2), &forgotten).expect("retained");
        Bodies::sweep(&place, &store, 3).await.expect("swept");
        assert!(!Bodies::contains(&place, &hash, 1).await.expect("listed"));
    }
}
