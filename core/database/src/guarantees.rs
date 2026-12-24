//! What the database guarantees of the log and the files, through [`Open`] and [`Database`], on
//! every storage alike: a bucket in memory and a folder.
//!
//! With `STORAGE=gs://<bucket>`, the tests of `guarantees::storage` run on that bucket instead, each in a
//! folder `test-<number>/` of its own, and delete what they wrote:
//!
//! ```console
//! $ export STORAGE=gs://<bucket> GOOGLE_APPLICATION_CREDENTIALS=<file>
//! $ cargo test -p database -- guarantees::storage
//! $ cargo test -p database -- --ignored --nocapture so_long
//! $ cargo test -p database -- --ignored --nocapture a_bucket_is_left_empty
//! ```
//!
//! The second times an append, the opening and a file of a gigabyte. The last deletes what a test that was
//! ended left. The file is of the type `external_account`: it says which file has a token of a locket's, and
//! for which audience, so the tests come to the bucket as the database does, by an exchange at Google.

mod model;
mod process;
mod storage;

use std::fs;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::Arc;

use bytes::Bytes;
use futures::{FutureExt as _, StreamExt as _};
use object_store::memory::InMemory;
use object_store::path::Path as Location;
use object_store::{ObjectStore as _, ObjectStoreExt as _};
use schema::TopicName;
use schema::database::{Hash, Position, Put, Record, Start};
use schema::identity::{Id, Locket};
use schema::test::{CLOUD, LOCKET, root, user};
use serde::Deserialize;
use tempfile::TempDir;

use crate::error::Error;
use crate::faults::{Faults, Faulty};
use crate::files::Contents;
use crate::store::{Appended, Head, Owner, Store};
use crate::{Identity, Open, Storage};

const NOTES: TopicName = TopicName::from_static("test.notes.v1");

/// How many requests a test makes at once.
const AT_ONCE: usize = 32;

/// Returns who the tests are to Google, as the file says that `GOOGLE_APPLICATION_CREDENTIALS` names.
pub(crate) fn identity() -> Option<Identity> {
    #[derive(Deserialize)]
    struct Credential {
        audience: String,
        credential_source: Source,
    }
    #[derive(Deserialize)]
    struct Source {
        file: PathBuf,
    }
    let path = std::env::var_os("GOOGLE_APPLICATION_CREDENTIALS")?;
    let credential = fs::read(path).expect("the credential's file");
    let credential = serde_json::from_slice(&credential);
    let Credential {
        audience,
        credential_source: Source { file },
    } = credential.expect("a credential of the type `external_account`");
    let token = move || {
        let token = fs::read_to_string(&file);
        token.map_err(|error| schema::Error::Retry(error.to_string()))
    };
    Some(Identity {
        audience,
        token: Arc::new(token),
    })
}

/// A storage of a test's own, and the directory of the database's host.
struct Place {
    storage: Storage,
    faults: Arc<Faults>,
    host: TempDir,
    /// The folder, where the storage is one.
    folder: Option<TempDir>,
}

impl Place {
    fn new(storage: Storage, faults: Arc<Faults>, folder: Option<TempDir>) -> Place {
        Place {
            storage,
            faults,
            host: tempfile::tempdir().expect("a directory"),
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
        let mut storage = Storage::open(address, identity()).expect("the storage's address");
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
        let number = getrandom::u64().expect("the system has randomness");
        vec![Place::at(&format!("{address}/test-{number:016x}"), None)]
    }

    /// Opens the log at `time`, as the process of the locket's one host.
    async fn try_open(&self, time: u64) -> Result<Open, Error> {
        self.open_of(locket(0), time).await
    }

    /// Opens the log at `time`, as the process of the one host of `locket`.
    async fn open_of(&self, locket: Id<Locket>, time: u64) -> Result<Open, Error> {
        let owner = Owner {
            locket,
            declaration: (1, Hash::of(b"")),
            host: CLOUD,
            process: 1,
        };
        Open::new(self.storage.clone(), &owner, None, self.host.path(), time).await
    }

    async fn open(&self, time: u64) -> Open {
        self.try_open(time).await.expect("the log opens")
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

/// Returns a put of `value` as the newest value of `key`.
fn note(key: &str, value: impl Into<Vec<u8>>) -> Put {
    Put {
        key: Some(key.to_owned()),
        value: Some(value.into()),
        file: None,
        expected: None,
    }
}

/// Appends `puts` to [`NOTES`] at time 1000.
async fn append(store: &Store, puts: &[Put]) -> Result<Appended, Error> {
    store.append(&user(), 1000, &NOTES, puts, None).await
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
