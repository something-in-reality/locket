//! `locket:blobstore` over files: an object larger than the guest's memory written from a stream
//! and read back, whole and by range.

use std::time::Instant;

use wasmtime::StoreLimitsBuilder;

use super::{App, log};

/// The size of the object.
const SIZE: u64 = 50 << 20;

/// The memory the guest's instance may grow to: a fifth of the object.
const MEMORY: usize = 10 << 20;

/// Returns the byte of the guest's pattern at `offset`.
fn pattern(offset: u64) -> u8 {
    (offset ^ (offset >> 8) ^ (offset >> 16) ^ (offset >> 24)) as u8
}

type Read = (Result<u64, String>,);

#[tokio::test(flavor = "multi_thread")]
async fn an_object_of_50_mib_is_written_and_read_whole_and_by_range_through_10_mib_of_memory() {
    let limits = StoreLimitsBuilder::new().memory_size(MEMORY).build();
    let app = App::start(log(&[]), limits).await;
    let names = || ("objects".to_owned(), "large".to_owned());

    let started = Instant::now();
    let (written,) = app
        .call::<_, (Result<(), String>,)>("write", ("objects".to_owned(), "large".to_owned(), SIZE))
        .await;
    let write_time = started.elapsed();
    written.expect("written");
    let files = std::fs::read_dir(app.directory.path())
        .expect("the directory")
        .map(|entry| entry.expect("an entry").path())
        .collect::<Vec<_>>();
    assert_eq!(files.len(), 1, "{files:?}");
    let bytes = std::fs::read(&files[0]).expect("the object's file");
    assert_eq!(bytes.len() as u64, SIZE);
    assert!(
        bytes
            .iter()
            .zip(0..)
            .all(|(byte, offset)| *byte == pattern(offset))
    );

    let started = Instant::now();
    let (whole,) = app
        .call::<_, Read>("read", (names().0, names().1, 0u64, SIZE - 1))
        .await;
    let read_time = started.elapsed();
    assert_eq!(whole, Ok(SIZE));

    let (start, end) = ((7 << 20) + 13, (41 << 20) + 17);
    let (range,) = app
        .call::<_, Read>("read", (names().0, names().1, start, end))
        .await;
    assert_eq!(range, Ok(end - start + 1));
    let (tail,) = app
        .call::<_, Read>("read", (names().0, names().1, SIZE - 100, u64::MAX))
        .await;
    assert_eq!(tail, Ok(100));

    let rate = |elapsed: std::time::Duration| (SIZE >> 20) as f64 / elapsed.as_secs_f64();
    println!(
        "50 MiB object through {} MiB of guest memory: written at {:.0} MiB/s, read at {:.0} MiB/s",
        MEMORY >> 20,
        rate(write_time),
        rate(read_time),
    );
}
