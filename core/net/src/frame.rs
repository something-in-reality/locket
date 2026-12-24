//! One way of a call as frames, by [`schema::wire`]'s format.

use std::io;

use bytes::Bytes;
use futures::{SinkExt as _, Stream, StreamExt as _, stream};
use schema::wire::Ended;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::codec::{FramedRead, FramedWrite, LengthDelimitedCodec};

use crate::Body;

/// The length of the longest frame.
pub(crate) const LONGEST: usize = 64 << 20;

fn codec() -> LengthDelimitedCodec {
    (LengthDelimitedCodec::builder().max_frame_length(LONGEST)).new_codec()
}

/// What follows the value.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Part {
    /// Never empty.
    Chunk(Bytes),
    Ended(Ended),
}

/// Reads one way of a call. An error is the loss of the connection.
pub(crate) struct Reader<R>(FramedRead<R, LengthDelimitedCodec>);

impl<R: AsyncRead + Unpin> Reader<R> {
    pub(crate) fn new(from: R) -> Reader<R> {
        Reader(FramedRead::new(from, codec()))
    }

    pub(crate) async fn value(&mut self) -> io::Result<Bytes> {
        let frame = self.0.next().await.ok_or(io::ErrorKind::UnexpectedEof)?;
        Ok(frame?.freeze())
    }

    pub(crate) async fn part(&mut self) -> io::Result<Part> {
        let chunk = self.value().await?;
        if !chunk.is_empty() {
            return Ok(Part::Chunk(chunk));
        }
        let ended = schema::decode(&self.value().await?);
        let ended = ended.map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        Ok(Part::Ended(ended))
    }

    /// Returns the chunks that follow the value, as they are asked for. A connection that is lost
    /// ends them with an error. `held` is dropped once they end.
    pub(crate) fn body(
        self,
        held: impl Send + 'static,
    ) -> impl Stream<Item = schema::Result<Bytes>> {
        stream::try_unfold((self, held), async |(mut from, held)| {
            match from.part().await.map_err(crate::Error::from)? {
                Part::Chunk(chunk) => Ok(Some((chunk, (from, held)))),
                Part::Ended(ended) => ended.map(|()| None),
            }
        })
    }
}

/// Writes one way of a call: `value`, at most [`LONGEST`], and `body`. A longer chunk ends the body
/// with an error.
pub(crate) async fn write<W>(to: W, value: Vec<u8>, mut body: Body) -> io::Result<()>
where
    W: AsyncWrite + Unpin,
{
    let mut to = FramedWrite::new(to, codec());
    to.send(Bytes::from(value)).await?;
    let ended: Ended = loop {
        match body.next().await {
            Some(Ok(chunk)) if chunk.is_empty() => {}
            Some(Ok(chunk)) if chunk.len() > LONGEST => break Err(crate::Error::TooLarge.into()),
            Some(Ok(chunk)) => to.send(chunk).await?,
            Some(Err(error)) => break Err(error),
            None => break Ok(()),
        }
    };
    drop(body);
    to.send(Bytes::new()).await?;
    to.send(Bytes::from(schema::encode(&ended))).await
}

#[cfg(test)]
mod tests {
    use expect_test::expect;
    use proptest::collection::vec;
    use proptest::prelude::*;
    use schema::Error;

    use super::*;

    fn written(value: &[u8], chunks: &[Vec<u8>], ended: &Ended) -> Vec<u8> {
        let chunks = chunks.iter().map(|chunk| Ok(Bytes::from(chunk.clone())));
        let body = chunks.chain(ended.clone().err().map(Err));
        let body = stream::iter(body.collect::<Vec<_>>()).boxed();
        let mut bytes = Vec::new();
        let written = futures::executor::block_on(write(&mut bytes, value.to_vec(), body));
        written.expect("a vector takes every byte");
        bytes
    }

    /// Reads one way of a call from `bytes`: its value, its chunks and how it ended, as far as they
    /// arrive.
    fn read(bytes: &[u8]) -> (Option<Bytes>, Vec<Bytes>, Option<Ended>) {
        futures::executor::block_on(async {
            let mut reader = Reader::new(bytes);
            let Ok(value) = reader.value().await else {
                return (None, Vec::new(), None);
            };
            let mut chunks = Vec::new();
            loop {
                match reader.part().await {
                    Ok(Part::Chunk(chunk)) => chunks.push(chunk),
                    Ok(Part::Ended(ended)) => return (Some(value), chunks, Some(ended)),
                    Err(_) => return (Some(value), chunks, None),
                }
            }
        })
    }

    proptest! {
        #[test]
        fn one_way_of_a_call_arrives_as_sent_and_a_part_of_it_never_as_whole(
            value: Vec<u8>,
            chunks in vec(vec(any::<u8>(), 1..50), 0..5),
            error: Option<String>,
            cut: prop::sample::Index,
        ) {
            let ended = error.map_or(Ok(()), |why| Err(Error::Reject(why)));
            let bytes = written(&value, &chunks, &ended);
            let (arrived, whole, end) = read(&bytes);
            prop_assert_eq!(arrived.as_deref(), Some(&value[..]));
            prop_assert_eq!(&whole, &chunks);
            prop_assert_eq!(end, Some(ended));
            let (arrived, part, end) = read(&bytes[..cut.index(bytes.len())]);
            prop_assert!(arrived.is_none_or(|arrived| arrived == value));
            prop_assert!(whole.starts_with(&part));
            prop_assert_eq!(end, None);
        }
    }

    #[test]
    fn the_frames_of_a_call_are_pinned() {
        let ended = Err(Error::Retry("no".to_owned()));
        let bytes = written(
            b"value",
            &[b"one".to_vec(), Vec::new(), b"2".to_vec()],
            &ended,
        );
        expect!["00000005 76616c7565 00000003 6f6e65 00000001 32 00000000 00000005 0100026e6f"]
            .assert_eq(&spaced(&bytes));
        expect!["00000000 00000000 00000001 00"].assert_eq(&spaced(&written(b"", &[], &Ok(()))));
    }

    fn spaced(mut bytes: &[u8]) -> String {
        let mut words = Vec::new();
        while let Some((length, rest)) = bytes.split_first_chunk::<4>() {
            let (frame, rest) = rest.split_at(u32::from_be_bytes(*length) as usize);
            words.push(hex::encode(length));
            words.push(hex::encode(frame));
            bytes = rest;
        }
        words.retain(|word| !word.is_empty());
        words.join(" ")
    }
}
