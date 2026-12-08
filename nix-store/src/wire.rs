//! The worker protocol's encoding, which NARs and exports share.
//!
//! - A number is a little-endian `u64`.
//! - A string is its length, its bytes, and zeroes to the next multiple of eight.
//! - A list is its length, then its items.
//! - A framed stream is a sequence of frames, each a length and that many bytes, ended by an empty
//!   frame.

use std::io;

use futures::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

/// The length of a frame of a framed stream, and of a read of a stream.
pub(crate) const FRAME: usize = 64 * 1024;

/// The longest string the daemon sends outside a NAR: a message, a path, a hash.
pub(crate) const STRING: u64 = 1 << 20;

/// An operation of the daemon, by its number in the protocol.
#[derive(Debug, Clone, Copy)]
#[repr(u64)]
pub(crate) enum Op {
    AddTempRoot = 11,
    QueryPathInfo = 26,
    QueryValidPaths = 31,
    NarFromPath = 38,
    AddToStoreNar = 39,
    QueryDerivationOutputMap = 41,
    BuildPathsWithResults = 46,
}

/// A request as the protocol encodes it, built in memory and written at once.
#[derive(Debug, Default)]
pub(crate) struct Request(Vec<u8>);

impl Request {
    /// Returns the request of operation `op`.
    pub(crate) fn new(op: Op) -> Request {
        Request::default().number(op as u64)
    }

    /// Appends a number.
    pub(crate) fn number(mut self, number: u64) -> Request {
        self.0.extend_from_slice(&number.to_le_bytes());
        self
    }

    /// Appends a string.
    pub(crate) fn string(mut self, bytes: impl AsRef<[u8]>) -> Request {
        put_string(&mut self.0, bytes);
        self
    }

    /// Appends a list of strings.
    pub(crate) fn strings<I>(self, strings: I) -> Request
    where
        I: IntoIterator,
        I::Item: AsRef<[u8]>,
        I::IntoIter: ExactSizeIterator,
    {
        let strings = strings.into_iter();
        let count = strings.len() as u64;
        strings.fold(self.number(count), Request::string)
    }

    /// Returns the request's bytes.
    #[cfg(test)]
    pub(crate) fn into_bytes(self) -> Vec<u8> {
        self.0
    }

    /// Writes the request to `writer` and flushes it.
    pub(crate) async fn write(self, writer: &mut (impl AsyncWrite + Unpin)) -> io::Result<()> {
        writer.write_all(&self.0).await?;
        writer.flush().await
    }
}

/// Appends `bytes` to `buffer` as a string.
pub(crate) fn put_string(buffer: &mut Vec<u8>, bytes: impl AsRef<[u8]>) {
    let bytes = bytes.as_ref();
    buffer.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    buffer.extend_from_slice(bytes);
    buffer.resize(buffer.len().next_multiple_of(8), 0);
}

/// Returns the zeroes a string of `len` bytes is padded with.
pub(crate) fn padding(len: u64) -> u64 {
    len.next_multiple_of(8) - len
}

/// Reads a number.
pub(crate) async fn number(reader: &mut (impl AsyncRead + Unpin)) -> io::Result<u64> {
    let mut bytes = [0; 8];
    reader.read_exact(&mut bytes).await?;
    Ok(u64::from_le_bytes(bytes))
}

/// Reads a string of at most `max` bytes, consuming its padding.
///
/// # Errors
///
/// Returns [`io::ErrorKind::InvalidData`] where the string is longer than `max`.
pub(crate) async fn bytes(reader: &mut (impl AsyncRead + Unpin), max: u64) -> io::Result<Vec<u8>> {
    let len = number(reader).await?;
    if len > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("string of {len} bytes, longer than {max}"),
        ));
    }
    let mut bytes = vec![0; (len + padding(len)) as usize];
    reader.read_exact(&mut bytes).await?;
    bytes.truncate(len as usize);
    Ok(bytes)
}

/// Reads a string of at most [`STRING`] bytes as UTF-8.
pub(crate) async fn string(reader: &mut (impl AsyncRead + Unpin)) -> io::Result<String> {
    String::from_utf8(bytes(reader, STRING).await?)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

/// Reads a list of strings.
pub(crate) async fn strings(reader: &mut (impl AsyncRead + Unpin)) -> io::Result<Vec<String>> {
    let count = number(reader).await?;
    let mut strings = Vec::new();
    for _ in 0..count {
        strings.push(string(reader).await?);
    }
    Ok(strings)
}

/// Writes what `source` reads to `writer` as a framed stream, returning once the last frame is
/// flushed.
///
/// Where `source` fails, the stream ends at the frames it gave, and its failure is returned
/// inside `Ok`: the daemon reads a whole stream that holds part of what it expects, and refuses
/// it.
///
/// # Errors
///
/// Returns the error of `writer`.
pub(crate) async fn frames(
    mut source: impl AsyncRead + Unpin,
    writer: &mut (impl AsyncWrite + Unpin),
) -> io::Result<io::Result<()>> {
    let mut frame = vec![0; FRAME];
    let read = loop {
        let (len, read) = match source.read(&mut frame).await {
            Ok(len) => (len, Ok(())),
            Err(error) => (0, Err(error)),
        };
        writer.write_all(&(len as u64).to_le_bytes()).await?;
        if len == 0 {
            break read;
        }
        writer.write_all(&frame[..len]).await?;
    };
    writer.flush().await?;
    Ok(read)
}

#[cfg(test)]
mod tests {
    use futures::executor::block_on;

    use super::*;

    // A string is padded to eight bytes and reads back without the padding.
    #[test]
    fn string_is_padded_to_eight_bytes() {
        let request = Request::new(Op::QueryPathInfo)
            .string("/nix/store")
            .strings(["", "ab"]);
        assert_eq!(
            hex::encode(request.into_bytes()),
            "1a00000000000000\
             0a000000000000002f6e69782f73746f7265000000000000\
             0200000000000000\
             0000000000000000\
             02000000000000006162000000000000"
        );
        let encoded = Request::default()
            .string("/nix/store")
            .strings(["", "ab"])
            .into_bytes();
        let mut reader = &encoded[..];
        block_on(async {
            assert_eq!(string(&mut reader).await.expect("a string"), "/nix/store");
            assert_eq!(strings(&mut reader).await.expect("strings"), ["", "ab"]);
        });
        assert!(reader.is_empty());
    }

    // A string longer than its bound is refused before it is read.
    #[test]
    fn string_longer_than_its_bound_is_refused() {
        let encoded = Request::default().string("abcdefghi").into_bytes();
        let refused = block_on(bytes(&mut &encoded[..], 8)).expect_err("a string over its bound");
        assert_eq!(refused.kind(), io::ErrorKind::InvalidData);
    }

    // A framed stream is each frame's length and bytes, then a frame of length zero; a source that
    // fails ends the stream at the frames it gave, and its failure is returned.
    #[test]
    fn frames_end_with_an_empty_frame() {
        let mut written = Vec::new();
        let read = block_on(frames(&b"nar"[..], &mut written)).expect("frames");
        read.expect("the source reads whole");
        assert_eq!(
            hex::encode(&written),
            "03000000000000006e61720000000000000000"
        );

        struct Lost;
        impl AsyncRead for Lost {
            fn poll_read(
                self: std::pin::Pin<&mut Self>,
                _: &mut std::task::Context<'_>,
                _: &mut [u8],
            ) -> std::task::Poll<io::Result<usize>> {
                std::task::Poll::Ready(Err(io::ErrorKind::ConnectionReset.into()))
            }
        }
        let mut written = Vec::new();
        let read = block_on(frames((&b"nar"[..]).chain(Lost), &mut written)).expect("frames");
        assert_eq!(
            read.expect_err("the source's failure").kind(),
            io::ErrorKind::ConnectionReset
        );
        assert_eq!(
            hex::encode(&written),
            "03000000000000006e61720000000000000000"
        );
    }
}
