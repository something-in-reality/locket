//! `locket:blob/store` over an in-memory iroh-blobs store, streamed both ways.

use floor::bindings::locket::plug::types::{Blob, Refusal};
use iroh_blobs::Hash;
use iroh_blobs::api::proto::BlobStatus;
use wasmtime::StoreLimitsBuilder;
use wasmtime_wasi::WasiCtx;
use wire::{CHUNK, pattern};

/// The bytes the guest adds and reads back.
const SIZE: usize = 5 << 20;

/// The guest's linear memory at most: less than the blob, so the guest streams it.
const MEMORY: usize = 4 << 20;

// Five MiB streamed into the store are named by their BLAKE3 hash and size, and stream back the
// same, through a guest whose memory is smaller than the blob.
#[tokio::test(flavor = "multi_thread")]
async fn a_blob_streams_in_and_out() {
    let mut state = super::state(WasiCtx::builder().build());
    state.limits = StoreLimitsBuilder::new().memory_size(MEMORY).build();
    let blobs = state.blobs.clone();
    let instance = super::start("blob", state).await;
    let roundtrip = instance.func::<(u32,), (Result<(Blob, Vec<u8>, u64), Refusal>,)>("roundtrip");
    let roundtrip = roundtrip.await.expect("`roundtrip`");
    let (done,) = instance
        .call_func(roundtrip, (SIZE as u32,))
        .await
        .expect("the guest answers");
    let Ok((added, read, length)) = done else { panic!("the blob round-trips") };

    let mut hasher = blake3::Hasher::new();
    for offset in (0..SIZE).step_by(CHUNK) {
        hasher.update(&pattern(offset as u64, CHUNK.min(SIZE - offset)));
    }
    let hash = hasher.finalize();
    assert_eq!(added.hash, hash.as_bytes());
    assert_eq!(added.size, SIZE as u64);
    assert_eq!(added.media_type, "application/octet-stream");
    assert_eq!((read.as_slice(), length), (hash.as_bytes().as_slice(), SIZE as u64));

    let status = blobs.store.status(Hash::from_bytes(*hash.as_bytes())).await;
    assert!(matches!(status, Ok(BlobStatus::Complete { size }) if size == SIZE as u64));
}
