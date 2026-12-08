//! A blob store that is a component: a 50 MiB blob added to one instance from a `stream<u8>` in
//! bounded memory, fetched by another a bao-verified range at a time through the host, a corrupted
//! chunk refused and the fetch resumed.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use edge::streams::ReadProducer;
use edge::{Instance, Peer, State};
use wasmtime::StoreLimitsBuilder;
use wasmtime::component::StreamReader;
use wasmtime_wasi::{FsPerms, WasiCtx};

/// The size of the blob.
const SIZE: usize = 50 * 1024 * 1024;

/// The memory a store's instance may grow to: a fifth of the blob.
const MEMORY: usize = 10 * 1024 * 1024;

type Answer = wasmtime::component::TypedFunc<(Vec<u8>,), (Result<Vec<u8>, String>,)>;

/// Starts a store in `directory`, bounded to [`MEMORY`], whose peer is `peer`.
async fn store(directory: &Path, peer: Option<Peer>) -> Arc<Instance<State>> {
    let mut wasi = WasiCtx::builder();
    wasi.preopened_dir(directory, "/blobs", FsPerms::ReadWrite)
        .expect("the directory opens");
    let mut state = State::new(wasi.build());
    state.peer = peer;
    state.limits = StoreLimitsBuilder::new().memory_size(MEMORY).build();
    Arc::new(super::start("blobs", state).await)
}

/// Returns a peer that asks `instance`'s `answer`, and flips a byte in the middle of its reply to
/// the request numbered `corrupt` (from 0), counted by `asked`.
async fn peer(
    instance: &Arc<Instance<State>>,
    corrupt: Option<u32>,
    asked: Arc<AtomicU32>,
) -> Peer {
    let answer: Answer = instance.func("answer").await.expect("`answer`");
    let instance = Arc::clone(instance);
    Arc::new(move |request| {
        let (instance, asked) = (Arc::clone(&instance), Arc::clone(&asked));
        Box::pin(async move {
            let (reply,) = instance
                .call_func(answer, (request,))
                .await
                .map_err(|error| format!("{error:#}"))?;
            let mut reply = reply?;
            if Some(asked.fetch_add(1, Ordering::Relaxed)) == corrupt {
                let middle = reply.len() / 2;
                reply[middle] ^= 0xff;
            }
            Ok(reply)
        })
    })
}

/// Returns the BLAKE3 hash of the file at `path`.
fn hash(path: &Path) -> blake3::Hash {
    let mut hasher = blake3::Hasher::new();
    hasher
        .update_reader(std::fs::File::open(path).expect("opened"))
        .expect("hashed");
    hasher.finalize()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_blob_is_fetched_verified_and_resumed_between_two_stores() {
    let directories = [(); 4].map(|()| tempfile::tempdir().expect("a directory"));
    let source = directories[3].path().join("source");
    let mut bytes = vec![0u8; SIZE];
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    for chunk in bytes.chunks_mut(8) {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        chunk.copy_from_slice(&state.to_le_bytes()[..chunk.len()]);
    }
    std::fs::write(&source, &bytes).expect("written");
    drop(bytes);
    let expected = hash(&source);

    // Added from a stream, through an instance whose memory is a fifth of the blob.
    let first = store(directories[0].path(), None).await;
    let add = first
        .func::<(StreamReader<u8>,), (Result<(Vec<u8>, u64), String>,)>("add")
        .await
        .expect("`add`");
    let file = tokio::fs::File::open(&source).await.expect("opened");
    let started = Instant::now();
    let added = first
        .call(move |accessor| {
            Box::pin(async move {
                let stream = accessor
                    .with(|mut store| StreamReader::new(&mut store, ReadProducer::new(file)))?;
                add.call_concurrent(accessor, (stream,)).await
            })
        })
        .await
        .expect("the instance runs")
        .expect("the guest answers");
    let add_time = started.elapsed();
    let (added, size) = added.0.expect("added");
    assert_eq!(
        (added.as_slice(), size),
        (expected.as_bytes().as_slice(), SIZE as u64)
    );
    assert_eq!(
        hash(&directories[0].path().join(expected.to_hex().as_str())),
        expected
    );

    // Fetched by a second store; the third reply is corrupted and refused after the replies
    // before it, and the chunk groups before the corruption in it, are verified and kept.
    let asked = Arc::new(AtomicU32::new(0));
    let corrupting = peer(&first, Some(2), Arc::clone(&asked)).await;
    let second = store(directories[1].path(), Some(corrupting)).await;
    let fetch = second
        .func::<(Vec<u8>,), (Result<u64, String>,)>("fetch")
        .await
        .expect("`fetch`");
    let (refused,) = second
        .call_func(fetch, (added.clone(),))
        .await
        .expect("the guest answers");
    let refused = refused.expect_err("a corrupted chunk is refused");
    assert!(refused.contains("refused after"), "{refused}");
    let partial = directories[1]
        .path()
        .join(format!("{}.partial", expected.to_hex()));
    let kept = std::fs::metadata(&partial).expect("the partial blob").len();
    assert!(kept > 2 * 1024 * 1024 && kept < 3 * 1024 * 1024, "{kept}");
    assert_eq!(kept % (16 * 1024), 0);
    println!("refused: {refused}; {kept} bytes kept");

    // Resumed from what was verified: the remaining requests alone are asked.
    let (resumed,) = second
        .call_func(fetch, (added.clone(),))
        .await
        .expect("the guest answers");
    assert_eq!(resumed, Ok(SIZE as u64));
    assert_eq!(asked.load(Ordering::Relaxed), 3 + 48);
    assert_eq!(
        hash(&directories[1].path().join(expected.to_hex().as_str())),
        expected
    );
    assert!(!partial.exists());

    // Throughput: a clean fetch of the whole blob by a third store, against copying the file.
    let clean = peer(&first, None, Arc::new(AtomicU32::new(0))).await;
    let third = store(directories[2].path(), Some(clean)).await;
    let fetch = third
        .func::<(Vec<u8>,), (Result<u64, String>,)>("fetch")
        .await
        .expect("`fetch`");
    let started = Instant::now();
    let (fetched,) = third
        .call_func(fetch, (added,))
        .await
        .expect("the guest answers");
    let fetch_time = started.elapsed();
    assert_eq!(fetched, Ok(SIZE as u64));
    assert_eq!(
        hash(&directories[2].path().join(expected.to_hex().as_str())),
        expected
    );
    let copy = directories[3].path().join("copy");
    let started = Instant::now();
    std::fs::copy(&source, &copy).expect("copied");
    let copy_time = started.elapsed();
    let started = Instant::now();
    let mut writer = std::fs::File::create(directories[3].path().join("written")).expect("created");
    std::io::copy(
        &mut std::fs::File::open(&source).expect("opened"),
        &mut writer,
    )
    .expect("written");
    writer.sync_all().ok();
    let written_time = started.elapsed();
    let rate =
        |elapsed: std::time::Duration| SIZE as f64 / (1024.0 * 1024.0) / elapsed.as_secs_f64();
    println!(
        "50 MiB blob: added from a stream (hash and outboard, memory bounded to {} MiB) at {:.0} MiB/s; fetched verified, 1 MiB a request, through the host at {:.0} MiB/s; native std::fs::copy {:.0} MiB/s; native read and write {:.0} MiB/s",
        MEMORY / (1024 * 1024),
        rate(add_time),
        rate(fetch_time),
        rate(copy_time),
        rate(written_time),
    );
}
