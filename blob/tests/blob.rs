//! `blob` on the test locket, with `log` and `blob` on every host, `one` the store host, and a
//! guest that reaches the store through `locket:blobstore`, each test named as the rule it states.
//!
//! The guest is built first, by `blob/guests/build`, and read from
//! `blob/guests/target/wasm32-wasip3/release`.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use iroh_blobs::api::proto::BlobStatus;
use kernel::Message;
use kernel::test::{Builder, Locket};
use locket::declaration::{Mode, Source};
use locket::{Error, Hash, Keep, Topic, native};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// What the app exports to the tests.
const APP: &str = "blob:app/app";

/// The container the app is granted to write.
const FILES: &str = "app:files@1";

/// A container the app is not granted.
const OTHER: &str = "app:other@1";

/// The store host.
const STORE: &str = "one";

/// The memory of the app, unless a test bounds it.
const MEMORY: u64 = 64 << 20;

/// The size of an object a test writes, unless it states one.
const SIZE: u64 = 3 << 20;

/// Returns the file of the guest `name`.
fn guest(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("guests/target/wasm32-wasip3/release")
        .join(format!("guest_{name}.wasm"))
}

/// Returns the milliseconds since the Unix epoch.
fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| {
        u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
    })
}

/// Returns the byte of the app's pattern at `offset`.
fn byte_at(offset: u64) -> u8 {
    (offset ^ (offset >> 8) ^ (offset >> 16) ^ (offset >> 24)) as u8
}

/// Returns the hash of the first `size` bytes of the app's pattern: an object the app writes.
fn written(size: u64) -> Hash {
    Hash::of(&(0..size).map(byte_at).collect::<Vec<_>>())
}

/// Returns the builder of a locket of `hosts` whose store host is [`STORE`], `log`, `blob` and
/// the app on every host, the app granted [`FILES`] to write and bounded to `memory`.
fn builder(hosts: &[&str], memory: u64) -> Builder {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let logs: BTreeMap<String, Arc<log::native::Component>> = hosts
        .iter()
        .map(|&host| {
            let log = log::native::Component::new(host, directory.path().join(host), now);
            (host.to_owned(), Arc::new(log))
        })
        .collect();
    let logs = Arc::new((logs, directory));
    let blobs = logs.clone();
    let mut builder = Locket::builder().seed(8);
    for host in hosts {
        builder = builder.host(host);
    }
    builder
        .stores(&[STORE])
        .native(hosts, native::log(), move |host: &str| logs.0[host].clone())
        .native(hosts, native::blob(), move |host: &str| {
            blob::Component::new(host, blobs.0[host].log())
        })
        .component("app", guest("app"), hosts)
        .edit("app", move |app| {
            app.memory = memory;
            app.grants
                .containers
                .insert(Topic::from_static(FILES), Mode::Write);
        })
}

/// Builds the locket of `builder`, states [`FILES`] among its topics, and waits until every
/// component runs.
async fn built(builder: Builder) -> Locket {
    let locket = builder.build().await;
    let mut declaration = locket.declaration().clone();
    declaration.serial = 2;
    declaration
        .topics
        .insert(Topic::from_static(FILES), Keep::Newest);
    locket.declare(&declaration);
    within(60, locket.running()).await;
    locket
}

/// Awaits `future`, failing past `seconds`.
async fn within<T>(seconds: u64, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(seconds), future)
        .await
        .expect("in time")
}

/// Asks the app on `host` its `function` with `params`, the postcard of its parameters' tuple.
async fn ask<P: Serialize, R: DeserializeOwned>(
    locket: &Locket,
    host: &str,
    function: &str,
    params: &P,
) -> Result<R, Error> {
    let app = locket.host(host).export("test", "app", APP, Some(host));
    let app = app.expect("the declaration states the app");
    let response = within(120, app.call(function, Message::of(params))).await;
    let response = response.unwrap_or_else(|error| panic!("`{function}` answers: {error}"));
    postcard::from_bytes(&response.bytes).expect("the response decodes")
}

/// Writes `size` bytes of the pattern as `object`, a container and a name, from the app on
/// `host`.
async fn write(locket: &Locket, host: &str, object: (&str, &str), size: u64) -> Result<(), Error> {
    ask(locket, host, "write", &(object.0, object.1, size, true)).await
}

/// Reads the bytes of `object`, a container and a name, from the first of `range` to its last
/// inclusive, from the app on `host`: their number, each checked against the pattern.
async fn read(
    locket: &Locket,
    host: &str,
    object: (&str, &str),
    range: (u64, u64),
) -> Result<u64, Error> {
    ask(
        locket,
        host,
        "read",
        &(object.0, object.1, range.0, range.1),
    )
    .await
}

/// Returns whether the store of `host` holds the blob `hash` whole.
async fn holds(locket: &Locket, host: &str, hash: Hash) -> bool {
    let store = locket.host(host).store().expect("the kernel runs");
    let status = store
        .blobs()
        .status(iroh_blobs::Hash::from_bytes(hash.0))
        .await;
    matches!(status, Ok(BlobStatus::Complete { .. }))
}

/// Waits until the collector of `host` has swept once from now.
async fn swept(locket: &Locket, host: &str) {
    let store = locket.host(host).store().expect("the kernel runs");
    within(60, store.swept()).await;
}

/// Advances the paused clock past a day, so every hold lapses, and waits for two sweeps of the
/// collector of `host`: the first removes the lapsed holds once it has marked, the second deletes
/// what they held.
async fn lapsed(locket: &Locket, host: &str) {
    tokio::time::advance(Duration::from_secs(24 * 60 * 60 + 1)).await;
    swept(locket, host).await;
    swept(locket, host).await;
}

/// Waits until the store of `host` holds the blob `hash` whole.
async fn pulled(locket: &Locket, host: &str, hash: Hash) {
    let pulled = async {
        while !holds(locket, host, hash).await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    within(120, pulled).await;
}

/// Writes an object of `size` bytes on `writer`, and reads it on `reader` whole, by a range, and
/// by a range past its end.
async fn written_and_read(locket: &Locket, writer: &str, reader: &str, size: u64) {
    let large = (FILES, "large");
    assert_eq!(write(locket, writer, large, size).await, Ok(()));
    assert_eq!(read(locket, reader, large, (0, size - 1)).await, Ok(size));
    let (start, end) = (size / 7 + 13, size / 5 * 4 + 17);
    assert_eq!(
        read(locket, reader, large, (start, end)).await,
        Ok(end - start + 1)
    );
    assert_eq!(
        read(locket, reader, large, (size - 100, u64::MAX)).await,
        Ok(100)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_object_written_on_one_host_is_read_on_another_whole_and_by_range() {
    let locket = built(builder(&["one", "two"], MEMORY)).await;
    written_and_read(&locket, "two", "one", SIZE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_write_whose_stream_ends_with_an_error_stores_no_object() {
    let locket = built(builder(&["one"], MEMORY)).await;
    let failing = (FILES, "notes", SIZE, false);
    let failed: Result<(), Error> = ask(&locket, "one", "write", &failing).await;
    assert!(matches!(failed, Err(Error::Reject(_))), "{failed:?}");
    let exists: Result<bool, Error> = ask(&locket, "one", "exists", &(FILES, "notes")).await;
    assert_eq!(exists, Ok(false));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_container_outside_the_grant_is_refused_for_a_read_and_for_a_write() {
    let locket = built(builder(&["one"], MEMORY)).await;
    let written = write(&locket, "one", (OTHER, "notes"), 1024).await;
    assert!(matches!(written, Err(Error::Reject(_))), "{written:?}");
    let refused = read(&locket, "one", (OTHER, "notes"), (0, 1023)).await;
    assert!(matches!(refused, Err(Error::Reject(_))), "{refused:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_object_of_50_mib_passes_through_a_guest_bounded_to_10_mib() {
    let locket = built(builder(&["one"], 10 << 20)).await;
    written_and_read(&locket, "one", "one", 50 << 20).await;
}

#[tokio::test(start_paused = true)]
async fn a_store_host_keeps_what_the_log_names_and_a_sweep_removes_a_blob_no_event_names() {
    let every = Duration::from_millis(200);
    let locket = built(builder(&["one", "two"], MEMORY).collect(every)).await;
    assert_eq!(write(&locket, "one", (FILES, "here"), SIZE).await, Ok(()));
    assert_eq!(
        write(&locket, "two", (FILES, "there"), SIZE + 1).await,
        Ok(())
    );
    pulled(&locket, STORE, written(SIZE + 1)).await;
    let store = locket.host(STORE).store().expect("the kernel runs");
    let unnamed = store
        .blobs()
        .add_slice(b"named by no event")
        .temp_tag()
        .await;
    let unnamed = Hash(*unnamed.expect("the blob is added").hash().as_bytes());
    lapsed(&locket, STORE).await;
    assert!(
        holds(&locket, STORE, written(SIZE)).await,
        "an object written here"
    );
    assert!(
        holds(&locket, STORE, written(SIZE + 1)).await,
        "an object pulled from `two`"
    );
    let Source::Blob(app) = locket.declaration().components["app"].source else {
        panic!("the app is WebAssembly");
    };
    assert!(
        holds(&locket, STORE, app.hash).await,
        "a component of the declaration"
    );
    assert!(
        !holds(&locket, STORE, unnamed).await,
        "a blob no event names"
    );
}

#[tokio::test(start_paused = true)]
async fn a_removed_object_s_blob_is_removed_by_the_next_sweep_once_its_hold_lapses() {
    let every = Duration::from_millis(200);
    let locket = built(builder(&["one"], MEMORY).collect(every)).await;
    assert_eq!(write(&locket, "one", (FILES, "notes"), SIZE).await, Ok(()));
    lapsed(&locket, STORE).await;
    assert!(
        holds(&locket, STORE, written(SIZE)).await,
        "an object named"
    );
    let deleted: Result<(), Error> = ask(&locket, "one", "delete", &(FILES, "notes")).await;
    assert_eq!(deleted, Ok(()));
    swept(&locket, STORE).await;
    assert!(
        !holds(&locket, STORE, written(SIZE)).await,
        "an object removed"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pull_that_would_fill_the_disk_is_refused() {
    let locket = built(builder(&["one", "two"], MEMORY).free("two", SIZE / 2)).await;
    assert_eq!(write(&locket, "one", (FILES, "large"), SIZE).await, Ok(()));
    let refused = read(&locket, "two", (FILES, "large"), (0, SIZE - 1)).await;
    assert!(matches!(refused, Err(Error::Reject(_))), "{refused:?}");
    assert!(!holds(&locket, "two", written(SIZE)).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_store_host_cut_off_from_the_author_s_host_holds_the_blob_once_the_network_heals() {
    let hosts = ["one", "two", "three"];
    let builder = builder(&hosts, MEMORY)
        .stores(&[STORE, "three"])
        .free(STORE, 0);
    let locket = built(builder).await;
    let (two, three) = (locket.host("two").id(), locket.host("three").id());
    locket.network().partition(two, three);
    assert_eq!(write(&locket, "two", (FILES, "cut"), SIZE).await, Ok(()));
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(
        !holds(&locket, "three", written(SIZE)).await,
        "pulled across the cut"
    );
    locket.network().heal(two, three);
    pulled(&locket, "three", written(SIZE)).await;
}
