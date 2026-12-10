//! Reaches the log through `locket:keyvalue`, and exports what a test asks of it, and a watcher
//! that records what it is told.
//!
//! The watcher traps when it is told the value `trap`, once: it marks the key `trapped` in the
//! bucket first, so the instance that replaces it is told again.

use std::fmt::Debug;
use std::sync::Mutex;

use exports::locket::keyvalue::watcher;
use exports::log::app::app::{self, Change, Contention, Refusal};
use locket::component::types::Error;
use locket::keyvalue::atomics::{self, Cas, CasError};
use locket::keyvalue::store::{self, Bucket};

wit_bindgen::generate!({ path: "wit", world: "log:app/guest", generate_all });

/// What the watcher was told, in order.
static WATCHED: Mutex<Vec<Change>> = Mutex::new(Vec::new());

/// Returns `error` as a refusal that names it.
fn refused(error: impl Debug) -> Error {
    Error::Reject(format!("{error:?}"))
}

/// Returns the bucket `name`.
async fn open(name: String) -> Result<Bucket, Error> {
    store::open(name).await.map_err(refused)
}

struct App;

export!(App);

/// Returns how `locket:keyvalue` refused a use.
fn store_refusal(error: store::Error) -> Refusal {
    match error {
        store::Error::NoSuchStore => Refusal::NoSuchStore,
        store::Error::AccessDenied => Refusal::AccessDenied,
        store::Error::Other(reason) => Refusal::Other(reason),
    }
}

/// Uses `topic` as `how` names it, and returns how the use was refused.
async fn probe(how: &str, topic: String) -> Result<(), Refusal> {
    let bucket = store::open(topic).await.map_err(store_refusal)?;
    let key = "probe".to_owned();
    match how {
        "get" => bucket.get(key).await.map(drop),
        "exists" => bucket.exists(key).await.map(drop),
        "keys" => bucket.list_keys(None).await.map(drop),
        "set" => bucket.set(key, b"probe".to_vec()).await,
        "delete" => bucket.delete(key).await,
        "increment" => atomics::increment(&bucket, key, 1).await.map(drop),
        "swap" => {
            let cas = Cas::new(&bucket, key).await.map_err(store_refusal)?;
            return atomics::swap(cas, b"probe".to_vec())
                .await
                .map_err(|error| match error {
                    CasError::StoreError(error) => store_refusal(error),
                    CasError::CasFailed(_) => Refusal::Other("cas-failed".to_owned()),
                });
        }
        how => return Err(Refusal::Other(format!("no use `{how}`"))),
    }
    .map_err(store_refusal)
}

impl app::Guest for App {
    async fn probe(how: String, topic: String) -> Result<Option<Refusal>, Error> {
        Ok(probe(&how, topic).await.err())
    }

    async fn get(bucket: String, key: String) -> Result<Option<Vec<u8>>, Error> {
        open(bucket).await?.get(key).await.map_err(refused)
    }

    async fn exists(bucket: String, key: String) -> Result<bool, Error> {
        open(bucket).await?.exists(key).await.map_err(refused)
    }

    async fn keys(bucket: String) -> Result<Vec<String>, Error> {
        let bucket = open(bucket).await?;
        let (mut keys, mut cursor) = (Vec::new(), None);
        loop {
            let page = bucket.list_keys(cursor).await.map_err(refused)?;
            keys.extend(page.keys);
            cursor = page.cursor;
            if cursor.is_none() {
                return Ok(keys);
            }
        }
    }

    async fn set(bucket: String, key: String, value: Vec<u8>) -> Result<(), Error> {
        open(bucket).await?.set(key, value).await.map_err(refused)
    }

    async fn delete(bucket: String, key: String) -> Result<(), Error> {
        open(bucket).await?.delete(key).await.map_err(refused)
    }

    async fn increment(bucket: String, key: String, delta: i64) -> Result<i64, Error> {
        let bucket = open(bucket).await?;
        atomics::increment(&bucket, key, delta)
            .await
            .map_err(refused)
    }

    async fn swap(bucket: String, key: String, value: Vec<u8>) -> Result<(), Error> {
        let bucket = open(bucket).await?;
        let cas = Cas::new(&bucket, key).await.map_err(refused)?;
        atomics::swap(cas, value).await.map_err(refused)
    }

    async fn contend(
        bucket: String,
        key: String,
        change: Vec<u8>,
        value: Vec<u8>,
    ) -> Result<Contention, Error> {
        let bucket = open(bucket).await?;
        let cas = Cas::new(&bucket, key.clone()).await.map_err(refused)?;
        bucket.set(key, change).await.map_err(refused)?;
        let cas = match atomics::swap(cas, value.clone()).await {
            Ok(()) => {
                return Ok(Contention {
                    failed: false,
                    current: None,
                    retried: false,
                });
            }
            Err(CasError::CasFailed(cas)) => cas,
            Err(CasError::StoreError(error)) => return Err(refused(error)),
        };
        let current = cas.current().await.map_err(refused)?;
        let retried = atomics::swap(cas, value).await.is_ok();
        Ok(Contention {
            failed: true,
            current,
            retried,
        })
    }

    async fn watched() -> Result<Vec<Change>, Error> {
        Ok(WATCHED.lock().map_err(refused)?.clone())
    }
}

impl watcher::Guest for App {
    async fn on_set(bucket: Bucket, key: String, value: Vec<u8>) {
        if value == b"trap"
            && bucket
                .get("trapped".to_owned())
                .await
                .ok()
                .flatten()
                .is_none()
        {
            bucket
                .set("trapped".to_owned(), b"yes".to_vec())
                .await
                .expect("the watcher marks the trap");
            panic!("the watcher traps once");
        }
        let read = bucket.get(key.clone()).await.ok().flatten();
        WATCHED.lock().expect("one thread").push(Change {
            key,
            value: Some(value),
            read,
        });
    }

    async fn on_delete(bucket: Bucket, key: String) {
        let read = bucket.get(key.clone()).await.ok().flatten();
        WATCHED.lock().expect("one thread").push(Change {
            key,
            value: None,
            read,
        });
    }
}
