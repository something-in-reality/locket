//! What the database guarantees of the log and the files, through [`Open`] and [`Database`], on
//! every storage alike: a bucket in memory and a folder.
//!
//! With `STORAGE=gs://<bucket>`, the tests of `guarantees::storage` run on that bucket instead, each in a
//! folder `test-<number>/` of its own, and delete what they wrote:
//!
//! ```console
//! $ export STORAGE=gs://<bucket> GOOGLE_APPLICATION_CREDENTIALS=<file>
//! $ cargo test -p database -- guarantees::storage
//! $ cargo test -p database -- --ignored --nocapture a_bucket_is_left_empty
//! ```
//!
//! The last deletes what a test that was ended left. The file is the JSON key of a service account that may read
//! and write the bucket's objects.

mod model;
mod process;
mod storage;

use std::fs;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use bytes::Bytes;
use futures::{FutureExt as _, StreamExt as _};
use object_store::ObjectStoreExt as _;
use object_store::memory::InMemory;
use object_store::path::Path as Location;
use schema::TopicName;
use schema::database::{self, Position, Put, Record, Start};
use schema::identity::{Id, Locket};
use schema::test::{CLOUD, LOCKET, root, user};
use tempfile::TempDir;

use crate::error::Error;
use crate::faults::{Faults, Faulty};
use crate::files::Contents;
use crate::store::Store;
use crate::{Open, Storage};

const NOTES: TopicName = TopicName::from_static("test.notes.v1");

/// How many requests a test makes at once.
const AT_ONCE: usize = 32;

/// Returns the key of the bucket, of the file that `GOOGLE_APPLICATION_CREDENTIALS` names.
pub(crate) fn key() -> Option<Vec<u8>> {
    let path = std::env::var_os("GOOGLE_APPLICATION_CREDENTIALS")?;
    Some(fs::read(path).expect("the key's file"))
}

/// A storage of a test's own.
struct Place {
    storage: Storage,
    faults: Arc<Faults>,
    /// The folder, where the storage is one.
    folder: Option<TempDir>,
}

impl Place {
    fn new(storage: Storage, faults: Arc<Faults>, folder: Option<TempDir>) -> Place {
        Place {
            storage,
            faults,
            folder,
        }
    }

    /// Returns a bucket in memory with `objects`.
    fn memory(objects: InMemory) -> Place {
        let (storage, faults) = Faulty::bucket("file:///srv/locket", objects);
        Place::new(storage, faults, None)
    }

    /// Returns the storage at `address`, with faults.
    fn at(address: &str, folder: Option<TempDir>) -> Place {
        let mut storage = Storage::open(address, key().as_deref()).expect("the storage's address");
        let faults = Arc::new(Faults::default());
        storage.objects = Arc::new(Faulty {
            objects: storage.objects,
            memory: None,
            faults: Arc::clone(&faults),
        });
        Place::new(storage, faults, folder)
    }

    fn folder() -> Place {
        let folder = tempfile::tempdir().expect("a directory");
        Place::at(&format!("file://{}", folder.path().display()), Some(folder))
    }

    /// Returns the storages that a test of [`storage`] runs on.
    fn all() -> Vec<Place> {
        let Ok(address) = std::env::var("STORAGE") else {
            return vec![Place::memory(InMemory::new()), Place::folder()];
        };
        let number = random();
        vec![Place::at(&format!("{address}/test-{number:016x}"), None)]
    }

    /// Opens the log.
    async fn open(&self) -> Open {
        self.open_of(locket(0)).await
    }

    /// Opens the log of `locket`.
    async fn open_of(&self, locket: Id<Locket>) -> Open {
        let open = Open::new(self.storage.clone(), locket, random()).await;
        open.expect("the log opens")
    }

    /// Deletes every object of the storage.
    async fn clear(&self) {
        let every = self.storage.list(&Location::default()).await;
        let every = futures::stream::iter(every.expect("listed"));
        let delete = async |object| self.storage.objects.delete(&object).await.expect("deleted");
        every.for_each_concurrent(AT_ONCE, delete).await;
    }
}

/// Runs `test` on each storage, and deletes what it wrote, also where it fails.
async fn on_each(test: impl AsyncFn(&Place)) {
    drop(tracing_subscriber::fmt().with_test_writer().try_init());
    for place in Place::all() {
        eprintln!("on `{}`", place.storage);
        let tested = AssertUnwindSafe(test(&place)).catch_unwind().await;
        place
            .faults
            .down
            .store(false, std::sync::atomic::Ordering::SeqCst);
        place
            .faults
            .lost
            .store(0, std::sync::atomic::Ordering::SeqCst);
        place.clear().await;
        if let Err(panic) = tested {
            std::panic::resume_unwind(panic);
        }
    }
}

/// Returns the id of the locket whose key is made from `seed`.
fn locket(seed: u64) -> Id<Locket> {
    root(seed).child(&LOCKET).id()
}

fn random() -> u64 {
    getrandom::u64().expect("the system has randomness")
}

/// Returns an id that is drawn at `time`.
fn drawn(time: u64) -> database::Id {
    database::Id(time, random())
}

/// Returns a put of `value` as the newest value of `key`.
fn note(key: &str, value: impl Into<Vec<u8>>) -> Put {
    Put {
        key: Some(key.to_owned()),
        value: Some(value.into()),
        file: None,
    }
}

/// Appends `puts` to [`NOTES`] at time 1000.
async fn append(store: &Store, puts: &[Put]) -> Result<Position, Error> {
    append_as(drawn(1000), store, puts).await
}

/// Makes the append `id` of `puts` to [`NOTES`] at time 1000.
async fn append_as(id: database::Id, store: &Store, puts: &[Put]) -> Result<Position, Error> {
    store.append(&user(), 1000, id, &NOTES, puts, None).await
}

/// Returns each event that `store` holds of [`NOTES`], in order.
async fn records(store: &Store) -> Vec<Record> {
    let (mut records, mut start) = (Vec::new(), Start::All);
    loop {
        let page = store.page(&NOTES, None, start).await.expect("a page");
        records.extend(page.events);
        if page.last {
            return records;
        }
        start = Start::After(page.next);
    }
}

/// Returns each value that `store` holds of [`NOTES`], in order.
async fn values(store: &Store) -> Vec<Vec<u8>> {
    let records = records(store).await.into_iter();
    records.filter_map(|record| record.value).collect()
}

fn contents(bytes: impl Into<Bytes>) -> Contents {
    futures::stream::iter([Ok(bytes.into())]).boxed()
}

/// Returns the bytes of `contents`.
async fn collected(contents: Contents) -> schema::Result<Vec<u8>> {
    let chunks = contents.collect::<Vec<_>>().await.into_iter();
    let chunks: Vec<Bytes> = chunks.collect::<schema::Result<_>>()?;
    Ok(chunks.concat())
}

/// Returns the position after the last of `count` events that begin at `first`.
fn after(first: Position, count: u64) -> Position {
    Position::from(u64::from(first) + count)
}
