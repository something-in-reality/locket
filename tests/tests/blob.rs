//! `blob` on the test locket, with `log` and `blob` on every host, `one` the store host, and a
//! guest that reaches the store through `locket:blobstore`, each test named as the rule it states.
//!
//! The guest is built first, by `blob/guests/build`, and read from
//! `blob/guests/target/wasm32-wasip3/release`.

use std::future::Future;
use std::path::PathBuf;
use std::time::Duration;

use kernel::Kernel;
use kernel::test::{Builder, Locket};
use schema::Schema;
use schema::declaration::{Mode, Source};
use schema::native::Request;
use schema::{Error, Hash, Keep, Name, Topic};
use serde::{Deserialize, Serialize};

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
        .join("../blob/guests/target/wasm32-wasip3/release")
        .join(format!("guest_{name}.wasm"))
}

/// Returns the byte of the app's pattern at `offset`.
fn byte_at(offset: u64) -> u8 {
    (offset ^ (offset >> 8) ^ (offset >> 16) ^ (offset >> 24)) as u8
}

/// Returns the hash of the first `size` bytes of the app's pattern: an object the app writes.
fn written(size: u64) -> Hash {
    Hash::of(&(0..size).map(byte_at).collect::<Vec<_>>())
}

/// States a function of `blob:app/app` as a request: its parameters, its name, and the `ok` of
/// its `result`.
macro_rules! function {
    ($request:ident ($($parameter:ty),*) = $function:literal -> $response:ty) => {
        #[doc = concat!("`blob:app/app`'s `", $function, "`.")]
        #[derive(Debug, Clone, Serialize, Deserialize, Schema)]
        struct $request($($parameter),*);

        impl Request for $request {
            const INTERFACE: &'static str = APP;
            const FUNCTION: &'static str = $function;
            type Response = $response;
        }
    };
}

function!(Write(String, String, u64, bool) = "write" -> ());
function!(Read(String, String, u64, u64) = "read" -> u64);
function!(Exists(String, String) = "exists" -> bool);
function!(Delete(String, String) = "delete" -> ());

/// A locket of the tests, and the operator's kernel of it, which asks each host's app.
struct Run {
    locket: Locket,
    operator: Kernel,
}

impl std::ops::Deref for Run {
    type Target = Locket;

    fn deref(&self) -> &Locket {
        &self.locket
    }
}

/// A locket of the tests, before it is built: its builder, and whether its hosts start without
/// the declaration.
struct Setup {
    builder: Builder,
    undeclared: bool,
}

impl Setup {
    /// Sweeps each host's collector each `every`.
    fn collect(self, every: Duration) -> Setup {
        Setup {
            builder: self.builder.collect(every),
            ..self
        }
    }

    /// States `bytes` free on the store of `host`: a pull that needs more is refused.
    fn free(self, host: &str, bytes: u64) -> Setup {
        Setup {
            builder: self.builder.free(host, bytes),
            ..self
        }
    }

    /// Makes `hosts`, in order, the store hosts.
    fn stores(self, hosts: &[&str]) -> Setup {
        Setup {
            builder: self.builder.stores(hosts),
            ..self
        }
    }
}

/// Returns the setup of a locket of `hosts` whose store host is [`STORE`], and the app on every
/// host, the app granted [`FILES`] to write and bounded to `memory`.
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
    let builder = builder
        .stores(&[STORE])
        .component("app", guest("app"), hosts)
        .edit("app", move |app| {
            app.memory = memory;
            app.grants
                .containers
                .insert(Topic::from_static(FILES), Mode::Write);
        });
    Setup {
        builder,
        undeclared,
    }
}

/// Builds the locket of `setup`; where it hands the hosts the declaration, states [`FILES`]
/// among its topics and waits until every component runs.
async fn built(setup: Setup) -> Run {
    let Setup {
        builder,
        undeclared,
    } = setup;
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
    let operator = locket.operator([], locket.directories("operator")).await;
    let operator = operator
        .start()
        .await
        .expect("the operator's kernel starts");
    let declaration = locket.declaration().clone();
    if !undeclared {
        let mut declaration = declaration;
        declaration.serial = 2;
        declaration
            .topics
            .insert(Topic::from_static(FILES), Keep::Newest);
        let declared = operator.declare(locket.sign(&declaration));
        declared.expect("the operator's kernel applies the declaration");
    }
    Run { locket, operator }
}

/// Awaits `future`, failing past `seconds`.
async fn within<T>(seconds: u64, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(seconds), future)
        .await
        .expect("in time")
}

/// Asks the app on `host` `request`, from the operator.
async fn ask<R: Request>(run: &Run, host: &str, request: R) -> Result<R::Response, Error> {
    let (host, app) = (
        host.parse::<Name>().expect("a host's name"),
        Name::from_static("app"),
    );
    let response = run.operator.request(Some(&host), &app, request);
    within(120, response).await.map(|response| response.value)
}

/// Writes `size` bytes of the pattern as `object`, a container and a name, from the app on
/// `host`.
async fn write(run: &Run, host: &str, object: (&str, &str), size: u64) -> Result<(), Error> {
    let request = Write(object.0.into(), object.1.into(), size, true);
    ask(run, host, request).await
}

/// Reads the bytes of `object`, a container and a name, from the first of `range` to its last
/// inclusive, from the app on `host`: their number, each checked against the pattern.
async fn read(
    run: &Run,
    host: &str,
    object: (&str, &str),
    range: (u64, u64),
) -> Result<u64, Error> {
    let request = Read(object.0.into(), object.1.into(), range.0, range.1);
    ask(run, host, request).await
}

/// Returns whether the store of `host` holds the blob `hash` whole.
async fn holds(locket: &Locket, host: &str, hash: Hash) -> bool {
    locket
        .blob(host)
        .holds(hash)
        .await
        .expect("the store answers")
}

/// Waits until the collector of `host` has swept once from now.
async fn swept(locket: &Locket, host: &str) {
    within(60, locket.blob(host).swept()).await;
}

/// Advances the paused clock past a day, so every hold lapses, and waits for two sweeps of the
/// collector of `host`: the first removes the lapsed holds once it has marked, the second deletes
/// what they held.
async fn lapsed(test: &Locket, host: &str) {
    tokio::time::advance(Duration::from_secs(24 * 60 * 60 + 1)).await;
    swept(test, host).await;
    swept(test, host).await;
}

/// Waits until the store of `host` holds the blob `hash` whole.
async fn pulled(test: &Locket, host: &str, hash: Hash) {
    let pulled = async {
        while !holds(test, host, hash).await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    within(120, pulled).await;
}

/// Writes an object of `size` bytes on `writer`, and reads it on `reader` whole, by a range, and
/// by a range past its end.
async fn written_and_read(locket: &Run, writer: &str, reader: &str, size: u64) {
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
    let failing = Write(FILES.into(), "notes".into(), SIZE, false);
    let failed: Result<(), Error> = ask(&locket, "one", failing).await;
    assert!(matches!(failed, Err(Error::Reject(_))), "{failed:?}");
    let exists = ask(&locket, "one", Exists(FILES.into(), "notes".into())).await;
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
    let unnamed = locket.blob(STORE).add(*b"named by no event").await;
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
    let unnamed = test.blob(STORE).add(*b"named by no event").await;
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
    let deleted = ask(&locket, "one", Delete(FILES.into(), "notes".into())).await;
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

#[tokio::test(flavor = "multi_thread")]
async fn a_host_pulls_a_blob_the_operator_wrote() {
    let Run { locket, operator } = built(builder(&["one", "two"], MEMORY)).await;
    let declared = operator
        .declaration()
        .expect("the operator's kernel holds a declaration");
    drop(operator);
    let mut app = declared.components["app"].clone();
    app.hosts = Vec::new();
    let operator = locket.operator(
        [(Name::from_static("app"), app)],
        locket.directories("operator"),
    );
    let operator = operator
        .await
        .start()
        .await
        .expect("the operator's kernel starts");
    operator
        .declare(locket.sign(&declared))
        .expect("the operator's kernel applies the declaration");
    let run = Run { locket, operator };
    let app = Name::from_static("app");
    let request = Write(FILES.into(), "large".into(), SIZE, true);
    let written_here = run.operator.request(None, &app, request);
    assert_eq!(
        within(120, written_here).await.map(|answer| answer.value),
        Ok(())
    );
    let whole = read(&run, "two", (FILES, "large"), (0, SIZE - 1)).await;
    assert_eq!(whole, Ok(SIZE));
    pulled(&run, STORE, written(SIZE)).await;
}
