//! The guarantees of the trait [`locket_core::Log`].

#![expect(clippy::unwrap_used, reason = "a test panics if it fails")]

use std::{collections::BTreeMap, io, pin::pin, sync::Mutex};

use locket_core::{
    AppendError, Author, Batch, Connected, Digest, Event, FailedUnit, Key, Log, Page, Position,
    contract, load_into, publish,
};
use locket_log::{Local, Store, storage};
use object_store::{ObjectStoreExt as _, path::Path};
use tokio::io::{AsyncRead, AsyncReadExt as _};

async fn open(url: &str) -> Store {
    Store::open(storage(url, None).unwrap()).await.unwrap()
}

#[tokio::test]
async fn memory() {
    contract::test(async || open("memory:///").await.log(Author::Locket).ordered()).await;
    contract::test(async || open("memory:///").await.log(Author::Locket)).await;
}

#[tokio::test]
async fn directory() {
    let parent = tempfile::tempdir().unwrap();
    contract::test(async || {
        let directory = tempfile::tempdir_in(&parent).unwrap().keep();
        open(&format!("file://{}", directory.display())).await.log(Author::Locket)
    })
    .await;
}

#[tokio::test]
async fn published_values_replace_those_below_the_prefix() {
    let log = open("memory:///").await.log(Author::Host("server".parse().unwrap())).ordered();
    let failed = |id: &str, reason: &str| (id.to_owned(), FailedUnit { reason: reason.into() });
    let values = async || {
        let events = log.read(&[Key::ALL], None).await.events;
        let value = |event: &Event| (event.key.id(), event.position);
        events.iter().map(value).collect::<BTreeMap<_, _>>()
    };
    publish(&log, "other", [failed("other/a", "1")].into()).await;
    publish(&log, "server", [failed("server/a", "1"), failed("server/b", "1")].into()).await;
    let before = values().await;

    publish(&log, "server", [failed("server/a", "1"), failed("server/c", "1")].into()).await;
    let after = values().await;
    assert_eq!(after.keys().collect::<Vec<_>>(), ["other/a", "server/a", "server/c"]);
    assert_eq!(before["server/a"], after["server/a"]);

    publish(&log, "server", [failed("server/a", "2"), failed("server/c", "1")].into()).await;
    assert!(values().await["server/a"] > after["server/a"]);
    publish::<Connected>(&log, "", BTreeMap::new()).await;
    assert_eq!(values().await.len(), 3);
}

/// A log to which another author appends a batch immediately before the first append.
struct Interrupted(Local, Mutex<Option<Batch>>);

impl Log for Interrupted {
    fn ordered(&self) -> Self {
        Self(self.0.ordered(), Mutex::default())
    }

    async fn read(&self, prefixes: &[Key], after: Option<Position>) -> Page {
        self.0.read(prefixes, after).await
    }

    async fn append(&self, batch: Batch) -> Result<Position, AppendError> {
        let other = self.1.lock().unwrap().take();
        if let Some(other) = other {
            self.0.append(other).await.unwrap();
        }
        self.0.append(batch).await
    }

    async fn store(&self, contents: impl AsyncRead + Send) -> io::Result<Digest> {
        self.0.store(contents).await
    }

    async fn load(&self, digest: Digest, offset: u64) -> Option<impl AsyncRead + Send> {
        self.0.load(digest, offset).await
    }
}

#[tokio::test]
async fn values_are_published_after_a_conflict() {
    let log = open("memory:///").await.log(Author::Locket);
    let failed = |reason: &str| FailedUnit { reason: reason.into() };
    let mut other = Batch::after(log.read(&[], None).await.position);
    other.publish("server/a", Some(&failed("other")));
    let interrupted = Interrupted(log.clone(), Mutex::new(Some(other)));

    publish(&interrupted, "server", [("server/a".into(), failed("this"))].into()).await;
    let events = log.read(&[Key::ALL], None).await.events;
    assert_eq!(events[0].decode().unwrap(), Some(failed("this")));
}

#[tokio::test]
async fn a_damaged_blob_is_an_error() {
    let storage = storage("memory:///", None).unwrap();
    let log = Store::open(storage.clone()).await.unwrap().log(Author::Locket);
    let digest = log.store(&b"photo"[..]).await.unwrap();
    let path = Path::from(format!("blob/{}", blake3::hash(b"photo")));
    assert_eq!(storage.head(&path).await.unwrap().size, 5);
    storage.put(&path, "other".into()).await.unwrap();
    let blob = log.load(digest, 0).await.unwrap();
    let error = pin!(blob).read_to_end(&mut Vec::new()).await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(error.to_string(), format!("the blob {digest} is damaged"));
    let error = load_into(&log, digest, || Ok(Vec::new())).await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
}
