//! Blobs: content added and read as streams through `locket:blob/store` by a component holding
//! less memory than the content; a blob the log names, read on a host that did not add it, from
//! the store host; an event acknowledged only once the store host holds what it names; and the
//! collector, which keeps what the log names and lets the rest go after a day.

use std::time::Duration;

use echo::{Add, Digest, Echo, Read};
use locket::{Blob, Client as _, Event as _, Hash, Interface, Package as _, Request as _};
use tests::{at, client, locket, prove, retried, start, wasm};
use verify::proofs::Proof;
use verify::prover::Prove;

/// The size of the content the first test streams: 5 MiB.
const SIZE: u64 = 5 << 20;

/// The memory `echo` holds in the first test: 4 MiB, less than [`SIZE`].
const BOUND: u64 = 4 << 20;

/// How long a host other than a store host holds a blob it added, and then how long the
/// collector may take to sweep it: a day and two hours.
const DAY: Duration = Duration::from_secs(26 * 60 * 60);

#[tokio::test(start_paused = true)]
async fn five_mebibytes_are_added_and_read_as_streams_under_a_smaller_memory_bound() {
    let builder = locket(11, &["one"])
        .component("echo", wasm("echo"), &["one"])
        .edit("echo", |echo| echo.memory = BOUND);
    let locket = start(client(
        builder,
        "caller",
        &["one"],
        &[(Echo::NAME, Interface::Client)],
    ))
    .await;
    let caller = locket.host("one").native("caller");

    let blob = caller.send(Add(SIZE)).await.expect("the content is added");
    let hash = Hash::of(&echo::content(0, SIZE));
    let expected = Blob {
        hash,
        size: SIZE,
        media_type: echo::MEDIA_TYPE.into(),
    };
    assert_eq!(blob, expected);
    let read = caller.send(Read(hash)).await.expect("the blob is read");
    assert_eq!(read, Digest { size: SIZE, hash });
}

#[tokio::test(start_paused = true)]
async fn a_blob_the_log_names_is_read_on_another_host_from_the_store_host() {
    let imports = [
        (Prove::PACKAGE, Interface::Client),
        (Echo::NAME, Interface::Client),
    ];
    let builder = locket(12, &["one", "two", "three"])
        .component("prover", wasm("prover"), &["two"])
        .component("echo", wasm("echo"), &["three"]);
    let locket = start(client(builder, "asker", &["two", "three"], &imports)).await;
    let proved = prove(&locket.host("two").native("asker"), "sha-chain", 1000).await;

    let (two, three) = (locket.host("two").id(), locket.host("three").id());
    locket.network().partition(two, three);
    locket.network().partition(two, locket.host("one").id());
    let asker = &locket.host("three").native("asker");
    let hash = proved.transcript.hash;
    let read = retried("the transcript's read", move || asker.send(Read(hash))).await;
    assert_eq!(
        read,
        Digest {
            size: proved.transcript.size,
            hash
        }
    );
    assert_eq!(hash, Hash::of(&verify::transcript("sha-chain", 1000)));
}

#[tokio::test(start_paused = true)]
async fn an_event_that_names_a_blob_is_appended_only_once_the_store_host_holds_it() {
    let imports = [
        (Prove::PACKAGE, Interface::Client),
        (Proof::TOPIC, Interface::Producer),
        (Proof::TOPIC, Interface::Reader),
    ];
    let builder = locket(13, &["one", "two"]).component("prover", wasm("prover"), &["two"]);
    let locket = start(client(builder, "asker", &["two"], &imports)).await;
    let asker = locket.host("two").native("asker");

    let unheld = tests::proof("unheld", 1, at("asker", "two"));
    let refused = asker.publish(&unheld).await;
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(
        asker
            .get::<Proof>(&"unheld".into())
            .await
            .expect("the proofs read"),
        None
    );

    let proved = prove(&asker, "unheld", 1).await;
    assert_eq!(proved.transcript, unheld.transcript);
    let published = asker
        .publish(&unheld)
        .await
        .expect("the transcript is held");
    let newest = asker
        .get::<Proof>(&"unheld".into())
        .await
        .expect("the proofs read");
    assert_eq!(
        newest.map(|record| (record.offset, record.value)),
        Some((published, Some(unheld)))
    );
}

#[tokio::test(start_paused = true)]
async fn the_collector_keeps_a_blob_the_log_names_and_lets_an_unnamed_one_go_after_a_day() {
    let imports = [
        (Prove::PACKAGE, Interface::Client),
        (Echo::NAME, Interface::Client),
    ];
    let builder = locket(14, &["one", "two"])
        .component("prover", wasm("prover"), &["two"])
        .component("echo", wasm("echo"), &["two"]);
    let locket = start(client(builder, "asker", &["two"], &imports)).await;
    let asker = locket.host("two").native("asker");
    let named = prove(&asker, "kept", 100).await.transcript;
    let unnamed = asker
        .send(Add(1 << 10))
        .await
        .expect("the content is added");
    assert!(
        asker.send(Read(unnamed.hash)).await.is_ok(),
        "a blob added is held"
    );

    tokio::time::sleep(DAY).await;
    let gone = asker.send(Read(unnamed.hash)).await;
    assert!(
        gone.is_err(),
        "an unnamed blob is held after a day: {gone:?}"
    );
    let kept = asker
        .send(Read(named.hash))
        .await
        .expect("a named blob is held");
    assert_eq!(
        kept,
        Digest {
            size: named.size,
            hash: named.hash
        }
    );
}
