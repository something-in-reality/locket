//! `blob`: content added and read in chunks under a small memory bound; what is pinned kept,
//! and what is not removed once its grace has passed; `log` pinning the blobs its events name.

use std::time::Duration;

use kernel::test::Locket;
use locket::blob::{self, GRACE, Response};
use locket::{Blob, Client as _, Hash, Principal, Result, pin};
use tests::{locket, start};
use verify::proofs::{Proof, TRANSCRIPT};

/// The memory `blob` holds in the test of a large blob: less than the blob and a copy of it.
const BOUND: u64 = 8 << 20;

/// The size of the large blob: 5 MiB.
const LARGE: u32 = 5 << 20;

/// The wait after which content nothing pins has been removed: its grace, and a sweep's pass.
const PAST_GRACE: Duration = GRACE.saturating_add(Duration::from_secs(2 * 60 * 60));

/// Returns `size` bytes that repeat no short pattern.
fn content(size: u32) -> Vec<u8> {
    (0..size)
        .map(|i| i.wrapping_mul(0x9E37_79B1).to_be_bytes()[0])
        .collect()
}

/// Returns the blob `blob` holds of `hash`, as the operator reads it.
async fn stat(locket: &Locket, hash: Hash) -> Result<Option<Blob>> {
    match locket.operator().send(&blob::Request::Stat(hash)).await? {
        Response::Stat(held) => Ok(held),
        other => panic!("a stat: {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn a_five_mebibyte_blob_is_added_and_read_under_a_small_memory_bound() -> Result<()> {
    let builder = locket(5, &["one"]).edit("blob", |blob| blob.memory = BOUND);
    let locket = start(builder).await;
    let operator = locket.operator();
    let content = content(LARGE);
    let added = blob::add(operator, TRANSCRIPT, &content).await?;
    let expected = Blob {
        hash: Hash::of(&content),
        size: u64::from(LARGE),
        media_type: TRANSCRIPT.into(),
    };
    assert_eq!(added, expected);
    let read = blob::read(operator, &added).await?;
    assert!(read == content, "the content read is not the content added");
    assert_eq!(stat(&locket, added.hash).await?, Some(expected));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn blob_keeps_a_pinned_blob_and_removes_an_unpinned_one_after_its_grace() -> Result<()> {
    let locket = start(locket(5, &["one"])).await;
    let operator = locket.operator();
    let kept = blob::add(operator, TRANSCRIPT, b"kept").await?;
    let loose = blob::add(operator, TRANSCRIPT, b"loose").await?;
    operator.send(&pin::Request::Pin(vec![kept.hash])).await?;

    tokio::time::sleep(PAST_GRACE).await;
    assert_eq!(stat(&locket, kept.hash).await?, Some(kept.clone()));
    assert_eq!(stat(&locket, loose.hash).await?, None);
    assert_eq!(blob::read(operator, &kept).await?, b"kept");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn log_pins_the_blobs_a_keys_newest_event_names() -> Result<()> {
    let locket = start(locket(5, &["one"])).await;
    let operator = locket.operator();
    let transcript = verify::transcript("pinned", 200);
    let named = blob::add(operator, TRANSCRIPT, &transcript).await?;
    let loose = blob::add(operator, TRANSCRIPT, b"loose").await?;
    let event = Proof {
        workload: "pinned".into(),
        steps: 200,
        transcript: named.clone(),
        requester: Principal::Operator,
    };
    operator.publish(&event).await?;

    tokio::time::sleep(PAST_GRACE).await;
    assert_eq!(stat(&locket, loose.hash).await?, None, "a sweep has passed");
    assert_eq!(stat(&locket, named.hash).await?, Some(named.clone()));

    operator.remove::<Proof>(&event.workload).await?;
    tokio::time::sleep(PAST_GRACE).await;
    assert_eq!(stat(&locket, named.hash).await?, None);
    Ok(())
}
