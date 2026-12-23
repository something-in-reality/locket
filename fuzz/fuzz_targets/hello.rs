//! Reads arbitrary bytes as the start of a TLS connection, as the proxy reads a ClientHello to
//! route it: at once, and in chunks as long as the first byte says. The bytes either are refused
//! or begin a ClientHello, which is read again from the bytes read with it, and the server name
//! and protocols read do not depend on the chunks.

#![no_main]

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use futures::executor::block_on;
use libfuzzer_sys::fuzz_target;
use proxy::fuzz::Hello;
use tokio::io::{AsyncRead, ReadBuf};

/// A connection whose bytes arrive in chunks of at most `chunk` bytes.
struct Chunked<'a> {
    bytes: &'a [u8],
    chunk: usize,
}

impl AsyncRead for Chunked<'_> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let length = self.chunk.min(self.bytes.len()).min(buf.remaining());
        let (read, rest) = self.bytes.split_at(length);
        buf.put_slice(read);
        self.bytes = rest;
        Poll::Ready(Ok(()))
    }
}

/// Returns the ClientHello at the start of `bytes`, read in chunks of at most `chunk` bytes.
fn read(bytes: &[u8], chunk: usize) -> Option<Hello> {
    block_on(Hello::read(&mut Chunked { bytes, chunk }))
}

fuzz_target!(|bytes: &[u8]| {
    let Some((&chunk, bytes)) = bytes.split_first() else {
        return;
    };
    let Some(hello) = read(bytes, bytes.len()) else {
        return;
    };
    assert!(
        bytes.starts_with(hello.bytes()),
        "a ClientHello is read from the start of the bytes"
    );
    assert_eq!(
        read(hello.bytes(), bytes.len()).as_ref(),
        Some(&hello),
        "a ClientHello is read again from the bytes read with it"
    );
    if let Some(chunked) = read(bytes, usize::from(chunk).max(1)) {
        assert_eq!(
            (chunked.name(), chunked.protocols()),
            (hello.name(), hello.protocols()),
            "a ClientHello is read the same whatever its chunks"
        );
    }
});
