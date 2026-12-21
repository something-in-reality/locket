//! Frames: how a stream of bytes is cut into values and chunks.
//!
//! A frame is its length in four bytes, big-endian, followed by that many bytes, at most
//! [`FRAME`]: tokio-util's [`LengthDelimitedCodec`], as [`codec`] configures it. Every stream
//! between two endpoints is a sequence of frames: a message's head, each stream the message
//! carries, and the values a protocol sends as the bytes of one of those streams ([`framed`],
//! [`unframed`]).

use std::io;

use bytes::{Bytes, BytesMut};
use futures::stream::{self, BoxStream};
use futures::{Stream, StreamExt as _};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio_util::codec::{
    Encoder as _, FramedRead, LengthDelimitedCodec, LengthDelimitedCodecError,
};
use tokio_util::io::StreamReader;

use crate::Error;

/// The maximum length of a frame, in bytes: QUIC's receive window on a connection.
pub const FRAME: usize = 64 << 20;

/// Returns the codec of every frame: a length of four bytes, big-endian, then at most [`FRAME`]
/// bytes.
#[must_use]
pub(crate) fn codec() -> LengthDelimitedCodec {
    LengthDelimitedCodec::builder()
        .max_frame_length(FRAME)
        .new_codec()
}

/// Returns `values` as the bytes of a stream: the postcard encoding of each value, as one frame.
/// A value whose encoding is longer than [`FRAME`] is replaced by [`schema::Error::Reject`].
pub fn framed<T: Serialize + 'static>(
    values: impl Stream<Item = T> + Send + 'static,
) -> BoxStream<'static, schema::Result<Bytes>> {
    let frames = values.map(|value| frame(&value).map_err(schema::Error::from));
    frames.boxed()
}

/// Returns the values carried by the frames of `bytes`, the inverse of [`framed`], whatever the
/// chunks the bytes arrive in.
///
/// The values end after the first error: the error `bytes` ends with, unchanged;
/// [`Error::Limit`] for a frame longer than [`FRAME`]; [`Error::Decode`] for a frame that is not
/// the postcard encoding of a `T`; or [`Error::Cut`] if `bytes` ends within a frame. Each `net`
/// error is converted to a [`schema::Error`].
pub fn unframed<T: DeserializeOwned + 'static>(
    bytes: BoxStream<'static, schema::Result<Bytes>>,
) -> BoxStream<'static, schema::Result<T>> {
    let bytes = bytes.map(|chunk| chunk.map_err(io::Error::other));
    let frames = FramedRead::new(StreamReader::new(bytes), codec());
    let values = stream::unfold(Some(frames), |frames| async move {
        let mut frames = frames?;
        let value = match frames.next().await? {
            Ok(frame) => schema::decode(&frame).map_err(|error| Error::Decode(error).into()),
            Err(error) => Err(match error.downcast::<schema::Error>() {
                Ok(ended) => ended,
                Err(error) => unframing(error).into(),
            }),
        };
        let frames = value.is_ok().then_some(frames);
        Some((value, frames))
    });
    values.boxed()
}

/// Returns the frame of `value`'s postcard encoding.
///
/// # Errors
///
/// [`Error::Limit`] if the encoding is longer than [`FRAME`].
pub(crate) fn frame(value: &(impl Serialize + ?Sized)) -> Result<Bytes, Error> {
    let mut frame = BytesMut::new();
    let encoded = Bytes::from(schema::encode(value));
    let limit = Error::Limit { limit: FRAME };
    codec().encode(encoded, &mut frame).map_err(|_| limit)?;
    Ok(frame.freeze())
}

/// Returns the number of `streams`, as the head of a message that carries them declares it.
///
/// # Errors
///
/// [`Error::Limit`] if there are more than `u32::MAX` streams.
pub(crate) fn count(streams: &[BoxStream<'static, schema::Result<Bytes>>]) -> Result<u32, Error> {
    u32::try_from(streams.len()).map_err(|_| Error::Limit {
        limit: u32::MAX as usize,
    })
}

/// Returns the frames that `chunk` of a stream crosses as: none if it is empty, and otherwise its
/// bytes in order, each frame [`FRAME`] bytes long but the last.
pub(crate) fn pieces(mut chunk: Bytes) -> impl Iterator<Item = Bytes> {
    std::iter::from_fn(move || {
        let length = chunk.len().min(FRAME);
        (length > 0).then(|| chunk.split_to(length))
    })
}

/// Returns whether `error`, which reading a frame failed with, is a frame longer than [`FRAME`].
pub(crate) fn too_long(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.is::<LengthDelimitedCodecError>())
}

/// Returns the error for `error`, which reading a frame failed with: [`Error::Limit`] for a
/// frame longer than [`FRAME`], and [`Error::Cut`] for a stream that failed or ended within a
/// frame.
pub(crate) fn unframing(error: io::Error) -> Error {
    if too_long(&error) {
        Error::Limit { limit: FRAME }
    } else {
        Error::cut(error)
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use futures::executor::block_on;
    use serde::Deserialize;

    use super::*;

    /// A value of a protocol, as [`framed`] and [`unframed`] carry it.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    enum Value {
        Item(u64),
        End(String),
    }

    /// Returns the values read from the frames of `bytes`, each chunk of the bytes
    /// `chunk` bytes long, and the stream ending with `ended` after them.
    fn read(
        bytes: &[u8],
        chunk: usize,
        ended: Option<schema::Error>,
    ) -> Vec<schema::Result<Value>> {
        let chunks = bytes
            .chunks(chunk)
            .map(|chunk| Ok(Bytes::copy_from_slice(chunk)));
        let chunks: Vec<_> = chunks.chain(ended.map(Err)).collect();
        block_on(unframed::<Value>(stream::iter(chunks).boxed()).collect())
    }

    /// Returns the bytes of the frames of `values`.
    fn written(values: Vec<Value>) -> Vec<u8> {
        let frames: Vec<_> = block_on(framed(stream::iter(values)).collect());
        let frames: schema::Result<Vec<Bytes>> = frames.into_iter().collect();
        frames.expect("each value is framed").concat()
    }

    #[test]
    fn a_frame_is_its_length_in_four_big_endian_bytes_then_its_bytes() {
        use tokio_util::codec::Decoder as _;

        let mut bytes = BytesMut::new();
        let encoded = codec().encode(Bytes::from_static(b"value"), &mut bytes);
        encoded.expect("a short value is framed");
        assert_eq!(bytes[..], *b"\0\0\0\x05value");
        let decoded = codec().decode(&mut bytes).expect("the frame is whole");
        assert_eq!(decoded.as_deref(), Some(&b"value"[..]));
    }

    #[test]
    fn values_cross_a_stream_whatever_its_chunks() {
        let values = vec![
            Value::Item(3),
            Value::End("no".into()),
            Value::Item(u64::MAX),
        ];
        let bytes = written(values.clone());
        for chunk in 1..=bytes.len() {
            let read: schema::Result<Vec<Value>> = read(&bytes, chunk, None).into_iter().collect();
            assert_eq!(read.as_ref(), Ok(&values), "chunks of {chunk} bytes");
        }
    }

    #[test]
    fn a_frame_longer_than_the_limit_is_refused() {
        let length = u32::try_from(FRAME + 1).expect("a frame's length fits four bytes");
        let read = read(&length.to_be_bytes(), 4, None);
        assert_eq!(read, [Err(Error::Limit { limit: FRAME }.into())]);
        let long = vec![0; FRAME];
        let framed: Vec<_> = block_on(framed(stream::iter([long])).collect());
        assert_eq!(framed, [Err(Error::Limit { limit: FRAME }.into())]);
    }

    #[test]
    fn the_error_bytes_end_with_ends_the_values_unchanged() {
        let bytes = written(vec![Value::Item(1)]);
        let ended = schema::Error::Reject("refused".into());
        let read = read(&bytes, bytes.len(), Some(ended.clone()));
        assert_eq!(read, [Ok(Value::Item(1)), Err(ended)]);
    }

    #[test]
    fn bytes_that_end_within_a_frame_end_cut() {
        let bytes = written(vec![Value::Item(1), Value::Item(2)]);
        let read = read(&bytes[..bytes.len() - 1], 1, None);
        assert_matches!(
            read.as_slice(),
            [Ok(Value::Item(1)), Err(schema::Error::Retry(_))]
        );
    }

    #[test]
    fn a_frame_of_another_type_ends_the_values() {
        let mut bytes = written(vec![Value::Item(1)]);
        bytes.extend(frame(&(7u8, 9u8)).expect("a pair is framed"));
        bytes.extend(written(vec![Value::Item(2)]));
        let read = read(&bytes, bytes.len(), None);
        assert_matches!(
            read.as_slice(),
            [Ok(Value::Item(1)), Err(schema::Error::Reject(_))]
        );
    }
}
