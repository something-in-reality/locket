//! A component that reaches the log and the blob store through `locket:keyvalue`,
//! `locket:messaging` and `locket:blobstore`: what the tests ask of it, a watcher that records what
//! it is told, and a handler that fails a message's first attempt where its data begins `fail`.

use std::collections::BTreeMap;
use std::sync::Mutex;

use futures::join;
use wit_bindgen::StreamResult;

use exports::locket::keyvalue::watcher;
use exports::locket::messaging::incoming_handler;
use exports::state::app::app::{self, Contention};
use locket::blobstore::{blobstore, container::Container};
use locket::keyvalue::atomics::{self, Cas, CasError};
use locket::keyvalue::store::{self, Bucket};
use locket::messaging::producer;
use locket::messaging::types::{self, Client, Message};
use wasi::clocks::monotonic_clock;

wit_bindgen::generate!({ path: "wit", world: "state:app/guest", generate_all });

/// The bytes one write or read of an object's stream takes.
const CHUNK: usize = 64 * 1024;

/// The messages handled: each one's topic, data, and the attempt that handled it.
static HANDLED: Mutex<Vec<(String, Vec<u8>, u32)>> = Mutex::new(Vec::new());

/// The attempts to handle each message's data so far.
static ATTEMPTS: Mutex<BTreeMap<Vec<u8>, u32>> = Mutex::new(BTreeMap::new());

/// What the watcher was told: each key, the value set, and the value then read.
type Watched = (String, Option<Vec<u8>>, Option<Vec<u8>>);

/// What the watcher was told, in order.
static WATCHED: Mutex<Vec<Watched>> = Mutex::new(Vec::new());

/// Returns the byte of the pattern at `offset`.
fn pattern(offset: u64) -> u8 {
    (offset ^ (offset >> 8) ^ (offset >> 16) ^ (offset >> 24)) as u8
}

fn error(error: impl std::fmt::Debug) -> String {
    format!("{error:?}")
}

struct App;

export!(App);

impl app::Guest for App {
    async fn get(bucket: String, key: String) -> Result<Option<Vec<u8>>, String> {
        let bucket = store::open(bucket).await.map_err(error)?;
        bucket.get(key).await.map_err(error)
    }

    async fn set(bucket: String, key: String, value: Vec<u8>) -> Result<(), String> {
        let bucket = store::open(bucket).await.map_err(error)?;
        bucket.set(key, value).await.map_err(error)
    }

    async fn contend(
        bucket: String,
        key: String,
        change: Vec<u8>,
        value: Vec<u8>,
    ) -> Result<Contention, String> {
        let bucket = store::open(bucket).await.map_err(error)?;
        let cas = Cas::new(&bucket, key.clone()).await.map_err(error)?;
        bucket.set(key, change).await.map_err(error)?;
        let cas = match atomics::swap(cas, value.clone()).await {
            Ok(()) => {
                return Ok(Contention {
                    failed: false,
                    current: None,
                    retried: false,
                });
            }
            Err(CasError::CasFailed(cas)) => cas,
            Err(CasError::StoreError(failed)) => return Err(error(failed)),
        };
        let current = cas.current().await.map_err(error)?;
        let retried = atomics::swap(cas, value).await.is_ok();
        Ok(Contention {
            failed: true,
            current,
            retried,
        })
    }

    async fn publish(topic: String, data: Vec<u8>) -> Result<(), String> {
        let client = Client::connect("log".to_owned()).await.map_err(error)?;
        producer::send(&client, topic, Message::new(&data))
            .await
            .map_err(error)
    }

    fn handled() -> Vec<(String, Vec<u8>, u32)> {
        HANDLED.lock().expect("one thread").clone()
    }

    fn watched() -> Vec<Watched> {
        WATCHED.lock().expect("one thread").clone()
    }

    async fn write(container: String, name: String, size: u64) -> Result<(), String> {
        let container = open(container).await?;
        let (mut writer, stream) = wit_stream::new::<u8>();
        let (end, ended) =
            wit_future::new::<Result<(), String>>(|| Err("the writer ended early".to_owned()));
        let write = async move {
            let mut sent = 0;
            while sent < size {
                let length = (size - sent).min(CHUNK as u64);
                let chunk = (sent..sent + length).map(pattern).collect();
                if !writer.write_all(chunk).await.is_empty() {
                    return;
                }
                sent += length;
            }
            drop(writer);
            let _ = end.write(Ok(())).await;
        };
        let (written, ()) = join!(container.write_data(name, (stream, ended)), write);
        written.map_err(error)
    }

    async fn read(container: String, name: String, start: u64, end: u64) -> Result<u64, String> {
        let container = open(container).await?;
        let (mut stream, ended) = container.get_data(name, start, end).await.map_err(error)?;
        let mut offset = start;
        let mut buffer = Vec::with_capacity(CHUNK);
        loop {
            let (result, read) = stream.read(buffer).await;
            if let Some(index) = read
                .iter()
                .zip(offset..)
                .position(|(byte, at)| *byte != pattern(at))
            {
                return Err(format!(
                    "byte {} differs from the pattern",
                    offset + index as u64
                ));
            }
            offset += read.len() as u64;
            buffer = read;
            buffer.clear();
            if let StreamResult::Dropped = result {
                break;
            }
        }
        ended.await?;
        Ok(offset - start)
    }

    async fn measure(bucket: String, count: u32) -> Result<(u64, u64), String> {
        let bucket = store::open(bucket).await.map_err(error)?;
        bucket
            .set("measured".to_owned(), b"0".to_vec())
            .await
            .map_err(error)?;
        let started = monotonic_clock::now();
        for _ in 0..count {
            bucket.get("measured".to_owned()).await.map_err(error)?;
        }
        let got = monotonic_clock::now();
        for _ in 0..count {
            bucket
                .set("measured".to_owned(), b"1".to_vec())
                .await
                .map_err(error)?;
        }
        let set = monotonic_clock::now();
        Ok((got - started, set - got))
    }
}

/// Returns the container `name`, created where it does not exist.
async fn open(name: String) -> Result<Container, String> {
    if blobstore::container_exists(name.clone()).await? {
        blobstore::get_container(name).await
    } else {
        blobstore::create_container(name).await
    }
}

impl incoming_handler::Guest for App {
    async fn handle(message: Message) -> Result<(), types::Error> {
        let data = message.data();
        let attempt = {
            let mut attempts = ATTEMPTS.lock().expect("one thread");
            let attempt = attempts.entry(data.clone()).or_default();
            *attempt += 1;
            *attempt
        };
        if data.starts_with(b"fail") && attempt == 1 {
            return Err(types::Error::Other(
                "failed on the first attempt".to_owned(),
            ));
        }
        let topic = message.topic().unwrap_or_default();
        HANDLED
            .lock()
            .expect("one thread")
            .push((topic, data, attempt));
        Ok(())
    }
}

impl watcher::Guest for App {
    async fn on_set(bucket: Bucket, key: String, value: Vec<u8>) {
        let read = bucket.get(key.clone()).await.ok().flatten();
        WATCHED
            .lock()
            .expect("one thread")
            .push((key, Some(value), read));
    }

    async fn on_delete(bucket: Bucket, key: String) {
        let read = bucket.get(key.clone()).await.ok().flatten();
        WATCHED.lock().expect("one thread").push((key, None, read));
    }
}
