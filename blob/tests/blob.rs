//! `blob` on the test locket, with `log` and `blob` on every host, `one` the store host, and a
//! guest that reaches the store through `locket:blobstore`, each test named as the rule it states.
//!
//! The guest is built first, by `blob/guests/build`, and read from
//! `blob/guests/target/wasm32-wasip3/release`.

use std::collections::BTreeMap;
use std::future::Future;
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kernel::test::{Builder, EPOCH, Locket, Paused};
use kernel::{Function, Native};
use schema::declaration::{Mode, Source, World};
use schema::{Error, Hash, Keep, Name, Topic, native};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// What the app exports to the tests.
const APP: &str = "blob:app/app";

/// The native component the tests send as.
const TEST: &str = "test";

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

/// The native component the tests send as, which imports the app's export.
struct Sender;

impl Native for Sender {
    const NAME: &'static str = TEST;
}

/// A locket of the tests, before it is built: its builder, and how each host's store opens.
struct Setup {
    builder: Builder,
    hosts: Vec<String>,
    /// How often each host's collector sweeps.
    collect: Duration,
    /// The bytes free on each host's store that states them; any other's are unbounded.
    free: BTreeMap<String, u64>,
    /// Whether the hosts start without the declaration.
    undeclared: bool,
}

impl Setup {
    /// Sweeps each host's collector each `every`.
    fn collect(self, every: Duration) -> Setup {
        Setup {
            collect: every,
            ..self
        }
    }

    /// States `bytes` free on the store of `host`: a pull that needs more is refused.
    fn free(mut self, host: &str, bytes: u64) -> Setup {
        self.free.insert(host.to_owned(), bytes);
        self
    }

    /// Makes `hosts`, in order, the store hosts.
    fn stores(self, hosts: &[&str]) -> Setup {
        Setup {
            builder: self.builder.stores(hosts),
            ..self
        }
    }
}

/// A locket of the tests: the test locket, and each host's `blob`.
struct Test {
    locket: Locket,
    blobs: BTreeMap<String, blob::Component>,
    _directory: tempfile::TempDir,
}

impl Deref for Test {
    type Target = Locket;

    fn deref(&self) -> &Locket {
        &self.locket
    }
}

/// Returns the setup of a locket of `hosts` whose store host is [`STORE`], `log`, `blob` and the
/// app on every host, the app granted [`FILES`] to write and bounded to `memory`.
fn builder(hosts: &[&str], memory: u64) -> Setup {
    setup(hosts, memory, false)
}

/// Returns the setup [`builder`] returns, its hosts started without the declaration where
/// `undeclared`.
fn setup(hosts: &[&str], memory: u64, undeclared: bool) -> Setup {
    let mut builder = Locket::builder().seed(8);
    for &host in hosts {
        builder = if undeclared {
            builder.undeclared(host)
        } else {
            builder.host(host)
        };
    }
    let sender = World {
        imports: vec![APP.to_owned()],
        exports: Vec::new(),
    };
    let builder = builder
        .stores(&[STORE])
        .native(hosts, sender, |_, _| Sender)
        .component("app", guest("app"), hosts)
        .edit("app", move |app| {
            app.memory = memory;
            app.grants
                .containers
                .insert(Topic::from_static(FILES), Mode::Write);
        });
    Setup {
        builder,
        hosts: hosts.iter().map(|&host| host.to_owned()).collect(),
        collect: blob::COLLECT,
        free: BTreeMap::new(),
        undeclared,
    }
}

/// Builds the locket of `setup`, with `log` and `blob` on every host; where it hands the hosts
/// the declaration, states [`FILES`] among its topics and waits until every component runs.
async fn built(setup: Setup) -> Test {
    let Setup {
        builder,
        hosts,
        collect,
        free,
        undeclared,
    } = setup;
    let directory = tempfile::tempdir().expect("a temporary directory");
    let root = directory.path().to_owned();
    let logs: Arc<Mutex<BTreeMap<String, log::Log>>> = Arc::default();
    let blobs: Arc<Mutex<BTreeMap<String, blob::Component>>> = Arc::default();
    let (made, held, kept) = (logs.clone(), logs, blobs.clone());
    let hosts: Vec<&str> = hosts.iter().map(String::as_str).collect();
    let builder = builder
        .handler(&hosts, native::log(), move |host, kernel| {
            let log = log::native::Component::new(kernel, root.join(host), now);
            let mut made = made.lock().expect("the logs' lock");
            made.insert(host.to_owned(), log.log());
            log
        })
        .blob(move |host, kernel, release| {
            let log = held.lock().expect("the logs' lock")[host].clone();
            let room = blob::Room::Memory(free.get(host).copied().unwrap_or(u64::MAX));
            let (kept, host) = (kept.clone(), host.to_owned());
            async move {
                let clock = Paused::new(EPOCH);
                let blob = blob::Component::open(kernel, log, room, clock, collect).await;
                let blob = blob.expect("the store opens");
                let released = blob.release(&release).await;
                released.expect("the release is added");
                let mut kept = kept.lock().expect("the blobs' lock");
                kept.insert(host, blob.clone());
                blob
            }
        });
    let locket = builder.build().await;
    if !undeclared {
        let mut declaration = locket.declaration().clone();
        declaration.serial = 2;
        declaration
            .topics
            .insert(Topic::from_static(FILES), Keep::Newest);
        locket.declare(&declaration);
        within(60, locket.running()).await;
    }
    let blobs = std::mem::take(&mut *blobs.lock().expect("the blobs' lock"));
    Test {
        locket,
        blobs,
        _directory: directory,
    }
}

/// Awaits `future`, failing past `seconds`.
async fn within<T>(seconds: u64, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(seconds), future)
        .await
        .expect("in time")
}

/// Asks the app on `host` its `function` with `params`, its parameters' tuple.
async fn ask<P: Serialize, R: DeserializeOwned>(
    locket: &Locket,
    host: &str,
    function: &str,
    params: P,
) -> Result<R, Error> {
    let app = Function {
        component: "app",
        interface: APP,
        name: function,
    };
    let host: Name = host.parse().expect("a host's name");
    let response = locket
        .host(&host)
        .call::<P, Result<R, Error>>(TEST, app, Some(&host), params);
    let response = within(120, response).await;
    let response = response.unwrap_or_else(|error| panic!("`{function}` answers: {error}"));
    response.value
}

/// Writes `size` bytes of the pattern as `object`, a container and a name, from the app on
/// `host`.
async fn write(locket: &Locket, host: &str, object: (&str, &str), size: u64) -> Result<(), Error> {
    ask(locket, host, "write", (object.0, object.1, size, true)).await
}

/// Reads the bytes of `object`, a container and a name, from the first of `range` to its last
/// inclusive, from the app on `host`: their number, each checked against the pattern.
async fn read(
    locket: &Locket,
    host: &str,
    object: (&str, &str),
    range: (u64, u64),
) -> Result<u64, Error> {
    ask(locket, host, "read", (object.0, object.1, range.0, range.1)).await
}

/// Returns whether the store of `host` holds the blob `hash` whole.
async fn holds(test: &Test, host: &str, hash: Hash) -> bool {
    test.blobs[host]
        .holds(hash)
        .await
        .expect("the store answers")
}

/// Waits until the collector of `host` has swept once from now.
async fn swept(test: &Test, host: &str) {
    within(60, test.blobs[host].swept()).await;
}

/// Advances the paused clock past a day, so every hold lapses, and waits for two sweeps of the
/// collector of `host`: the first removes the lapsed holds once it has marked, the second deletes
/// what they held.
async fn lapsed(test: &Test, host: &str) {
    tokio::time::advance(Duration::from_secs(24 * 60 * 60 + 1)).await;
    swept(test, host).await;
    swept(test, host).await;
}

/// Waits until the store of `host` holds the blob `hash` whole.
async fn pulled(test: &Test, host: &str, hash: Hash) {
    let pulled = async {
        while !holds(test, host, hash).await {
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
    let unnamed = locket.blobs[STORE].add(*b"named by no event").await;
    let unnamed = unnamed.expect("the blob is added");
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
async fn a_host_skips_its_sweep_until_it_holds_a_declaration() {
    let every = Duration::from_millis(200);
    let test = built(setup(&[STORE], MEMORY, true).collect(every)).await;
    let unnamed = test.blobs[STORE].add(*b"named by no event").await;
    let unnamed = unnamed.expect("the blob is added");
    lapsed(&test, STORE).await;
    assert!(holds(&test, STORE, unnamed).await, "the sweep is skipped");
    let mut declaration = test.declaration().clone();
    declaration
        .topics
        .insert(Topic::from_static(FILES), Keep::Newest);
    test.declare(&declaration);
    let removed = async {
        while holds(&test, STORE, unnamed).await {
            swept(&test, STORE).await;
        }
    };
    within(60, removed).await;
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
