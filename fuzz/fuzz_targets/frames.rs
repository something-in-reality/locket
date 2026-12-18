//! Reads arbitrary bytes as the frames of a message's head, of a stream's name and of a stream's
//! end, the bytes cut into chunks as long as the first byte says: the values read do not depend on
//! the chunks, and each value is read again from its own frame.

#![no_main]

use std::fmt::Debug;

use bytes::Bytes;
use futures::executor::block_on;
use futures::{StreamExt as _, stream};
use libfuzzer_sys::fuzz_target;
use schema::wire::{End, MessageHead, StreamName};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// Returns the values that the frames of `chunks` carry.
fn read<T: DeserializeOwned + 'static>(chunks: Vec<Bytes>) -> Vec<schema::Result<T>> {
    let bytes = stream::iter(chunks.into_iter().map(Ok)).boxed();
    block_on(net::unframed(bytes).collect())
}

/// Reads `bytes` as the frames of values of `T`, at once and in chunks of `cut` bytes.
fn check<T>(bytes: &[u8], cut: usize)
where
    T: Serialize + DeserializeOwned + Clone + PartialEq + Debug + Send + 'static,
{
    let whole = read::<T>(vec![Bytes::copy_from_slice(bytes)]);
    let chunks = read::<T>(bytes.chunks(cut).map(Bytes::copy_from_slice).collect());
    assert_eq!(
        whole, chunks,
        "frames are read the same whatever their chunks"
    );
    for value in whole.into_iter().flatten() {
        let framed = block_on(net::framed(stream::iter([value.clone()])).collect::<Vec<_>>());
        let framed: schema::Result<Vec<Bytes>> = framed.into_iter().collect();
        let framed = framed.expect("a value read from a frame is framed again");
        assert_eq!(
            read::<T>(framed),
            [Ok(value)],
            "a value is read from its own frame"
        );
    }
}

fuzz_target!(|bytes: &[u8]| {
    let Some((&cut, bytes)) = bytes.split_first() else {
        return;
    };
    let cut = usize::from(cut).max(1);
    check::<MessageHead>(bytes, cut);
    check::<StreamName>(bytes, cut);
    check::<End>(bytes, cut);
});
