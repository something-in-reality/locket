//! The messages of a stream. Each is preceded by its length, a `u32` in network byte order.

use std::io;

use futures::{StreamExt as _, stream};
use locket_core::{Digest, Event, Position, Prefix, Signed};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio_util::io::{ReaderStream, StreamReader};

use crate::Contents;

/// The largest part of a blob in one message, in bytes.
const PART: usize = 64 * 1024;

pub(crate) type Reader = Box<dyn AsyncRead + Send + Unpin>;
pub(crate) type Writer = Box<dyn AsyncWrite + Send + Unpin>;

/// The first message of a stream: its purpose.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Purpose {
    /// Calls one function of the log.
    Log(Call),
}

/// A call of a function of the log.
///
/// The answer is a message with the function's `Result`. The contents of a blob follow
/// [`Call::PutBlob`], or the answer to [`Call::GetBlob`].
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Call {
    Append(Vec<Signed<Event>>),
    Read(Prefix, Option<Position>),
    PutBlob,
    GetBlob(Digest, u64),
}

pub(crate) async fn write<T: Serialize>(writer: &mut Writer, message: &T) -> io::Result<()> {
    let bytes = postcard::to_stdvec(message).map_err(io::Error::other)?;
    write_bytes(writer, &bytes).await
}

pub(crate) async fn read<T: DeserializeOwned>(reader: &mut Reader) -> io::Result<T> {
    postcard::from_bytes(&read_bytes(reader).await?).map_err(io::Error::other)
}

/// Writes `contents` in parts, and an empty message after the last one.
pub(crate) async fn write_blob(
    mut writer: Writer,
    contents: impl AsyncRead + Unpin,
) -> io::Result<()> {
    let mut parts = ReaderStream::with_capacity(contents, PART);
    while let Some(part) = parts.next().await {
        write_bytes(&mut writer, &part?).await?;
    }
    write_bytes(&mut writer, &[]).await
}

/// Returns the contents that [`write_blob`] writes.
pub(crate) fn read_blob(reader: Reader) -> Contents {
    let parts = stream::try_unfold(reader, async |mut reader| {
        let part = read_bytes(&mut reader).await?;
        io::Result::Ok((!part.is_empty()).then(|| (io::Cursor::new(part), reader)))
    });
    Box::pin(StreamReader::new(parts.boxed()))
}

async fn write_bytes(writer: &mut Writer, bytes: &[u8]) -> io::Result<()> {
    let length = u32::try_from(bytes.len()).map_err(io::Error::other)?;
    writer.write_u32(length).await?;
    writer.write_all(bytes).await?;
    writer.flush().await
}

async fn read_bytes(reader: &mut Reader) -> io::Result<Vec<u8>> {
    let length = reader.read_u32().await?;
    let mut bytes = Vec::new();
    let read = reader.take(length.into()).read_to_end(&mut bytes).await?;
    if read < length as usize {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(bytes)
}
