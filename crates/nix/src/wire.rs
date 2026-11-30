//! The worker protocol's encoding: a number is a little-endian `u64`, and a string is its length,
//! its bytes and zeroes to the next multiple of eight. A list is its length, then its items. A
//! framed stream is a sequence of frames, each a length and that many bytes, ended by a frame of
//! length zero.

use std::io;

use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

use crate::error::{Error, Result};
use crate::store_path::StorePath;

/// The length of a frame a framed stream carries, and of a read from the daemon.
pub(crate) const FRAME: usize = 64 * 1024;

/// The operations this client asks the daemon for, by their numbers in the protocol.
#[derive(Debug, Clone, Copy)]
#[repr(u64)]
pub(crate) enum Op {
    AddToStore = 7,
    AddTempRoot = 11,
    SetOptions = 19,
    AddIndirectRoot = 12,
    QueryPathInfo = 26,
    NarFromPath = 38,
    AddToStoreNar = 39,
    BuildPathsWithResults = 46,
}

/// A request as the protocol encodes it, built in memory and written at once.
#[derive(Debug, Default)]
pub(crate) struct Request(Vec<u8>);

impl Request {
    /// Returns the request of operation `op`.
    pub(crate) fn new(op: Op) -> Self {
        Request::default().number(op as u64)
    }

    /// Appends a number.
    pub(crate) fn number(mut self, number: u64) -> Self {
        self.0.extend_from_slice(&number.to_le_bytes());
        self
    }

    /// Appends a string.
    pub(crate) fn bytes(mut self, bytes: impl AsRef<[u8]>) -> Self {
        put_string(&mut self.0, bytes);
        self
    }

    /// Appends a list of strings.
    pub(crate) fn strings<I>(self, strings: I) -> Self
    where
        I: IntoIterator,
        I::Item: AsRef<[u8]>,
        I::IntoIter: ExactSizeIterator,
    {
        let strings = strings.into_iter();
        let count = strings.len() as u64;
        strings.fold(self.number(count), Request::bytes)
    }

    /// Writes the request to `writer` and flushes it.
    pub(crate) async fn write(self, writer: &mut (impl AsyncWrite + Unpin)) -> Result<()> {
        writer.write_all(&self.0).await.map_err(Error::Daemon)?;
        writer.flush().await.map_err(Error::Daemon)
    }
}

/// Appends `bytes` to `buffer` as a string: its length, its bytes, and zeroes to the next multiple
/// of eight. A NAR writes its strings the same way.
pub(crate) fn put_string(buffer: &mut Vec<u8>, bytes: impl AsRef<[u8]>) {
    let bytes = bytes.as_ref();
    buffer.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    buffer.extend_from_slice(bytes);
    buffer.resize(buffer.len().next_multiple_of(8), 0);
}

/// Reads a number.
pub(crate) async fn number(reader: &mut (impl AsyncRead + Unpin)) -> Result<u64> {
    reader.read_u64_le().await.map_err(Error::Daemon)
}

/// Reads a string's bytes, consuming its padding.
pub(crate) async fn bytes(reader: &mut (impl AsyncRead + Unpin)) -> Result<Vec<u8>> {
    let len = number(reader).await?;
    let padded = len.next_multiple_of(8);
    let mut bytes = Vec::new();
    (&mut *reader)
        .take(padded)
        .read_to_end(&mut bytes)
        .await
        .map_err(Error::Daemon)?;
    if bytes.len() as u64 != padded {
        return Err(Error::Daemon(io::ErrorKind::UnexpectedEof.into()));
    }
    bytes.truncate(
        usize::try_from(len)
            .map_err(io::Error::other)
            .map_err(Error::Daemon)?,
    );
    Ok(bytes)
}

/// Reads a string as UTF-8.
pub(crate) async fn string(reader: &mut (impl AsyncRead + Unpin)) -> Result<String> {
    String::from_utf8(bytes(reader).await?).map_err(|error| Error::Protocol {
        expected: "a UTF-8 string",
        found: String::from_utf8_lossy(error.as_bytes()).into_owned(),
    })
}

/// Reads a list of strings.
pub(crate) async fn strings(reader: &mut (impl AsyncRead + Unpin)) -> Result<Vec<String>> {
    let count = number(reader).await?;
    let mut strings = Vec::new();
    for _ in 0..count {
        strings.push(string(reader).await?);
    }
    Ok(strings)
}

/// Reads a store path, as the protocol writes one: its absolute path.
pub(crate) async fn store_path(reader: &mut (impl AsyncRead + Unpin)) -> Result<StorePath> {
    string(reader).await?.parse()
}

/// Writes `source` to `writer` as a framed stream, and returns once its last frame is flushed. A
/// source that fails ends the stream at the frames it gave, and its error is returned inside
/// `Ok`: the daemon then reads a whole stream that holds part of what it expects.
///
/// # Errors
///
/// [`Error::Daemon`] when `writer` fails.
pub(crate) async fn frames(
    mut source: impl AsyncRead + Unpin,
    writer: &mut (impl AsyncWrite + Unpin),
) -> Result<io::Result<()>> {
    let mut frame = vec![0; FRAME];
    let read = loop {
        let (len, read) = match source.read(&mut frame).await {
            Ok(len) => (len, Ok(())),
            Err(error) => (0, Err(error)),
        };
        writer
            .write_all(&(len as u64).to_le_bytes())
            .await
            .map_err(Error::Daemon)?;
        if len == 0 {
            break read;
        }
        writer
            .write_all(&frame[..len])
            .await
            .map_err(Error::Daemon)?;
    };
    writer.flush().await.map_err(Error::Daemon)?;
    Ok(read)
}

#[cfg(test)]
mod tests {
    use super::*;

    // A string is its length, its bytes and zeroes to eight bytes, and reads back without them.
    #[tokio::test]
    async fn string_is_padded_to_eight_bytes() {
        let request = Request::new(Op::QueryPathInfo)
            .bytes("/nix/store")
            .strings(["", "ab"]);
        assert_eq!(
            hex::encode(&request.0),
            "1a00000000000000\
             0a000000000000002f6e69782f73746f7265000000000000\
             0200000000000000\
             0000000000000000\
             02000000000000006162000000000000"
        );
        let mut reader = &request.0[8..];
        assert_eq!(string(&mut reader).await.expect("a string"), "/nix/store");
        assert_eq!(
            strings(&mut reader).await.expect("strings"),
            ["", "ab"].map(String::from)
        );
        assert!(reader.is_empty());
    }

    // A framed stream is each frame's length and bytes, then a frame of length zero.
    #[tokio::test]
    async fn frames_end_with_an_empty_frame() {
        let mut written = Vec::new();
        let read = frames(&b"nar"[..], &mut written).await.expect("frames");
        assert!(read.is_ok());
        assert_eq!(
            hex::encode(&written),
            "03000000000000006e61720000000000000000"
        );
    }

    // A source that fails after a frame ends the stream there, and its failure is returned.
    #[tokio::test]
    async fn failed_source_ends_the_stream() {
        struct Lost;

        impl AsyncRead for Lost {
            fn poll_read(
                self: std::pin::Pin<&mut Self>,
                _: &mut std::task::Context<'_>,
                _: &mut tokio::io::ReadBuf<'_>,
            ) -> std::task::Poll<io::Result<()>> {
                std::task::Poll::Ready(Err(io::ErrorKind::ConnectionReset.into()))
            }
        }

        let mut written = Vec::new();
        let source = (&b"nar"[..]).chain(Lost);
        let read = frames(source, &mut written).await.expect("frames");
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
