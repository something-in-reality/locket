//! Frames: a frame is its length in four bytes, big-endian, then at most [`FRAME`] bytes. Every
//! stream between two endpoints is a sequence of them.

use std::io;

use bytes::{Bytes, BytesMut};
use serde::Serialize;
use tokio_util::codec::{Encoder as _, LengthDelimitedCodec, LengthDelimitedCodecError};

use crate::Error;

/// The maximum length of a frame, in bytes: QUIC's receive window on a connection.
pub const FRAME: usize = 64 << 20;

#[must_use]
pub(crate) fn codec() -> LengthDelimitedCodec {
    LengthDelimitedCodec::builder()
        .max_frame_length(FRAME)
        .new_codec()
}

pub(crate) fn frame(value: &(impl Serialize + ?Sized)) -> Result<Bytes, Error> {
    let mut frame = BytesMut::new();
    let encoded = Bytes::from(schema::encode(value));
    let limit = Error::Limit { limit: FRAME };
    codec().encode(encoded, &mut frame).map_err(|_| limit)?;
    Ok(frame.freeze())
}

/// Returns the frames that `chunk` of a stream crosses as: none if it is empty.
pub(crate) fn pieces(mut chunk: Bytes) -> impl Iterator<Item = Bytes> {
    std::iter::from_fn(move || {
        let length = chunk.len().min(FRAME);
        (length > 0).then(|| chunk.split_to(length))
    })
}

pub(crate) fn unframing(error: io::Error) -> Error {
    match error.downcast::<LengthDelimitedCodecError>() {
        Ok(_) => Error::Limit { limit: FRAME },
        Err(error) => Error::cut(error),
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use tokio_util::codec::Decoder as _;

    use super::*;

    #[test]
    fn a_frame_is_its_length_in_four_big_endian_bytes_then_its_bytes() {
        let mut framed = BytesMut::from(frame("value").expect("a short value is framed"));
        assert_eq!(framed[..], *b"\0\0\0\x06\x05value");
        let read = codec().decode(&mut framed).expect("the frame is whole");
        assert_eq!(read.as_deref(), Some(&b"\x05value"[..]));
    }

    #[test]
    fn a_frame_longer_than_the_limit_is_refused() {
        let length = u32::try_from(FRAME + 1).expect("a frame's length fits four bytes");
        let mut long = BytesMut::from(&length.to_be_bytes()[..]);
        let read = codec().decode(&mut long).map_err(unframing);
        assert_matches!(read, Err(Error::Limit { limit: FRAME }));
        assert_matches!(frame(&vec![0u8; FRAME]), Err(Error::Limit { limit: FRAME }));
    }
}
