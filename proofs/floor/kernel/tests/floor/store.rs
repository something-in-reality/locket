//! The log's store in a component: redb in a preopened `/state`, one long-lived instance.

use std::path::Path;
use std::time::{Duration, Instant};

use floor::{Instance, State};
use wasmtime::component::TypedFunc;
use wasmtime_wasi::{FsPerms, WasiCtx};
use wire::{Reply, Request};

/// The guest's `answer`.
type Answer = TypedFunc<(Vec<u8>,), (Result<Vec<u8>, String>,)>;

/// The guest's instance over `directory`, and its `answer`.
async fn store(directory: &Path) -> (Instance<State>, Answer) {
    let mut wasi = WasiCtx::builder();
    wasi.preopened_dir(directory, "/state", FsPerms::ReadWrite)
        .expect("the state directory opens");
    let instance = super::start("store", super::state(wasi.build())).await;
    let answer = instance.func("answer").await.expect("the guest exports `answer`");
    (instance, answer)
}

/// Asks `instance` `request`.
async fn ask(instance: &Instance<State>, answer: Answer, request: &Request) -> Reply {
    let (reply,) = instance
        .call_func(answer, (wire::encode(request),))
        .await
        .expect("the guest answers");
    let reply = reply.expect("the guest answers without error");
    wire::decode(&reply).expect("a reply decodes")
}

/// Returns a directory on the build directory's disk, where a sync reaches the disk.
fn directory() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("a directory")
}

// A batch appended by one instance is read back by the next instance on the same directory.
#[tokio::test(flavor = "multi_thread")]
async fn records_outlive_the_instance_and_its_store() {
    let directory = directory();
    let (instance, answer) = store(directory.path()).await;
    let batch = vec![b"one".to_vec(), b"two".to_vec(), b"three".to_vec()];
    let appended = ask(&instance, answer, &Request::Append(batch.clone())).await;
    assert_eq!(appended, Reply::Appended(0));
    drop(instance.end().await.expect("the instance ends"));

    let (instance, answer) = store(directory.path()).await;
    for (offset, record) in (0..).zip(&batch) {
        let read = ask(&instance, answer, &Request::Read(offset)).await;
        assert_eq!(read, Reply::Record(Some(record.clone())));
    }
    assert_eq!(ask(&instance, answer, &Request::Read(3)).await, Reply::Record(None));
}

// Batches in flight at once on one instance are each stored whole, at offsets of their own.
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_batches_are_each_stored_whole() {
    let directory = directory();
    let (instance, answer) = store(directory.path()).await;
    let batch = |tag: u8| (0..500u32).map(|n| [&[tag][..], &n.to_le_bytes()].concat()).collect();
    let (a, b) = (Request::Append(batch(b'a')), Request::Append(batch(b'b')));
    let (first, second) = tokio::join!(ask(&instance, answer, &a), ask(&instance, answer, &b));
    let (Reply::Appended(first), Reply::Appended(second)) = (first, second) else {
        panic!("both batches append");
    };
    assert_eq!(first.abs_diff(second), 500, "the batches do not interleave");
    for (start, tag) in [(first, b'a'), (second, b'b')] {
        for n in [0u32, 250, 499] {
            let read = ask(&instance, answer, &Request::Read(start + u64::from(n))).await;
            assert_eq!(read, Reply::Record(Some([&[tag][..], &n.to_le_bytes()].concat())));
        }
    }
    assert_eq!(ask(&instance, answer, &Request::Count).await, Reply::Count(1000));
}

/// The number of single-record transactions timed.
const TRANSACTIONS: u32 = 1000;

/// Times `TRANSACTIONS` durable single-record transactions.
async fn time(mut append: impl AsyncFnMut(Vec<u8>)) -> Duration {
    let start = Instant::now();
    for n in 0..TRANSACTIONS {
        append(n.to_le_bytes().to_vec()).await;
    }
    start.elapsed()
}

// The time of 1,000 durable single-record transactions in the guest, and natively on the same
// disk; printed with `--nocapture`.
#[tokio::test(flavor = "multi_thread")]
async fn single_record_transactions_are_timed() {
    let directory = directory();
    let (instance, answer) = store(directory.path()).await;
    let guest = time(async |record| {
        let reply = ask(&instance, answer, &Request::Append(vec![record])).await;
        assert!(matches!(reply, Reply::Appended(_)));
    })
    .await;
    assert_eq!(ask(&instance, answer, &Request::Count).await, Reply::Count(TRANSACTIONS.into()));

    let native = directory.path().join("native.redb");
    let database = redb::Database::create(native).expect("the native database");
    let table: redb::TableDefinition<u64, &[u8]> = redb::TableDefinition::new("records");
    let mut offset = 0;
    let native = time(async |record| {
        let transaction = database.begin_write().expect("a transaction");
        transaction
            .open_table(table)
            .expect("the table")
            .insert(offset, record.as_slice())
            .expect("an insert");
        transaction.commit().expect("a commit");
        offset += 1;
    })
    .await;
    eprintln!(
        "{TRANSACTIONS} durable single-record transactions: guest {guest:?} ({:?} each), native {native:?} ({:?} each)",
        guest / TRANSACTIONS,
        native / TRANSACTIONS,
    );
}
