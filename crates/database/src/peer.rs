//! The requests between the instances of `database` on different hosts, on
//! `locket:database/peer`: each function's name, its values and its answer, and the way a
//! subscription's items travel as the bytes of a stream.
//!
//! A request's value is the postcard of its type here, and its answer's value the postcard of a
//! `Result` whose error is a [`Refusal`]. A body travels as a stream of the message, in the order
//! of the puts that carry one.

use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use bytes::{Buf as _, Bytes, BytesMut};
use futures::stream::BoxStream;
use futures::{Stream, StreamExt as _};
use net::Message;
use schema::database::{Conflict, Hash, Item, Offset, Put, Start};
use schema::declaration::Mode;
use schema::{Principal, TopicName};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::store::{Applied, Held};

/// The functions of `locket:database/peer`.
pub(crate) mod function {
    /// A Raft vote, to the node it names.
    pub(crate) const VOTE: &str = "vote";
    /// A Raft pre-vote, to the node it names.
    pub(crate) const PRE_VOTE: &str = "pre-vote";
    /// Raft's entries, to the node they name.
    pub(crate) const APPEND_ENTRIES: &str = "append-entries";
    /// A Raft snapshot, its file the message's stream, to the node it names.
    pub(crate) const SNAPSHOT: &str = "snapshot";
    /// The instance's node, and whether its store has begun the group.
    pub(crate) const HELLO: &str = "hello";
    /// The leader's read index.
    pub(crate) const READ_INDEX: &str = "read-index";
    /// An admitted command, to the leader.
    pub(crate) const SUBMIT: &str = "submit";
    /// An author's append, to a member.
    pub(crate) const APPEND: &str = "append";
    /// An author's subscription, to a member.
    pub(crate) const SUBSCRIBE: &str = "subscribe";
    /// An author's read of a body, to a member.
    pub(crate) const READ: &str = "read";
    /// A body by its hash, from a member that keeps it.
    pub(crate) const FETCH: &str = "fetch";
    /// A body kept on another member, so that a majority of voters keeps it.
    pub(crate) const STORE: &str = "store";
}

/// A Raft message to the node `target`, which the receiving instance checks is its own.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ToNode<T> {
    pub(crate) target: u64,
    pub(crate) message: T,
}

/// The answer to `hello`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Hello {
    /// The instance's node, if it is a member.
    pub(crate) node: Option<u64>,
    /// Whether its store has begun or joined the group.
    pub(crate) initialized: bool,
}

/// A command an instance asks the leader to append, whose bodies are stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Submission {
    /// An append by `author`.
    Append {
        author: Principal,
        batch: Vec<Put<Held>>,
    },
    /// A hold of the bodies `hashes`.
    Hold { hashes: Vec<Hash> },
}

/// An author's append, forwarded to a member: each put says whether it carries a body, whose
/// bytes are the message's streams in order.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Append {
    pub(crate) author: Principal,
    pub(crate) batch: Vec<Put<()>>,
}

/// An author's subscription, forwarded to a member. A resumed subscription begins after the last
/// offset its author read.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Subscribe {
    pub(crate) author: Principal,
    pub(crate) topic: TopicName,
    pub(crate) key: Option<String>,
    pub(crate) start: Start,
    pub(crate) after: Option<Offset>,
}

/// An author's read of a body, forwarded to a member.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Read {
    pub(crate) author: Principal,
    pub(crate) hash: Hash,
}

/// A body kept on another member under `generation`, its bytes the message's stream.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Keep {
    pub(crate) hash: Hash,
    pub(crate) generation: u64,
}

/// What a subscription's stream carries: each item, then how it ended.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Delivery {
    Item(Item),
    End(Refusal),
}

/// Why an instance refused a request, as one instance tells another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Refusal {
    Unavailable(String),
    /// Refused by the declaration of `serial`.
    Denied {
        author: Principal,
        topic: TopicName,
        how: Mode,
        serial: u64,
    },
    Invalid(String),
    Unnamed(Hash),
    Body(schema::Error),
    Store(String),
}

impl Refusal {
    /// Returns `error` as a refusal by the declaration of `serial`.
    pub(crate) fn of(error: &Error, serial: u64) -> Refusal {
        let report = schema::Report::new(error).to_string();
        match error {
            Error::Unavailable(_) | Error::Topic(_) => Refusal::Unavailable(report),
            Error::Denied { author, topic, how } => Refusal::Denied {
                author: author.clone(),
                topic: topic.clone(),
                how: *how,
                serial,
            },
            Error::Invalid(reason) => Refusal::Invalid(reason.clone()),
            Error::Unnamed(hash) => Refusal::Unnamed(*hash),
            Error::Body(error) => Refusal::Body(error.clone()),
            Error::Store(_) => Refusal::Store(report),
        }
    }

    /// Returns the refusal as the instance holding the declaration of `serial` returns it: a
    /// denial by an older declaration may not hold by its own, so the operation may be asked
    /// again.
    pub(crate) fn error(self, serial: Option<u64>) -> Error {
        match self {
            Refusal::Unavailable(reason) => Error::unavailable(reason),
            Refusal::Denied { serial: judged, .. }
                if serial.is_some_and(|serial| serial > judged) =>
            {
                Error::unavailable(format!("refused by the older declaration {judged}"))
            }
            Refusal::Denied {
                author, topic, how, ..
            } => Error::Denied { author, topic, how },
            Refusal::Invalid(reason) => Error::Invalid(reason),
            Refusal::Unnamed(hash) => Error::Unnamed(hash),
            Refusal::Body(error) => Error::Body(error),
            Refusal::Store(reason) => Error::Store(std::io::Error::other(reason)),
        }
    }
}

/// The answer to a request, as its message's value carries it.
pub(crate) type Answer<T> = std::result::Result<T, Refusal>;

/// Returns the message of `value` and `streams`.
pub(crate) fn message<T: Serialize>(
    value: &T,
    streams: Vec<BoxStream<'static, schema::Result<Bytes>>>,
) -> Message {
    Message {
        value: schema::encode(value),
        streams,
    }
}

/// Returns the value of `message` as a `T`, and its streams.
///
/// # Errors
///
/// Returns [`schema::Error::Reject`] if the value is not the postcard of a `T`.
pub(crate) fn value<T: DeserializeOwned>(
    message: Message,
) -> schema::Result<(T, Vec<BoxStream<'static, schema::Result<Bytes>>>)> {
    let value = schema::decode(&message.value)?;
    Ok((value, message.streams))
}

/// Returns the answer a response carries, as the instance holding the declaration of `serial`
/// returns it, and the response's streams.
///
/// # Errors
///
/// Returns the refusal, [`Error::Unavailable`] for a failure to reach the instance, and
/// [`Error::Invalid`] for a response that does not decode.
pub(crate) fn answer<T: DeserializeOwned>(
    response: schema::Result<Message>,
    serial: Option<u64>,
) -> Result<(T, Vec<BoxStream<'static, schema::Result<Bytes>>>)> {
    let response = response.map_err(Error::unavailable)?;
    let (answer, streams) = value::<Answer<T>>(response).map_err(Error::unavailable)?;
    Ok((answer.map_err(|refusal| refusal.error(serial))?, streams))
}

/// Returns `deliveries` as the bytes of a stream: each one a frame, its length in four bytes
/// little-endian and then its postcard.
pub(crate) fn framed(
    deliveries: impl Stream<Item = Delivery> + Send + 'static,
) -> BoxStream<'static, schema::Result<Bytes>> {
    deliveries
        .map(|delivery| {
            let bytes = schema::encode(&delivery);
            let length = u32::try_from(bytes.len()).expect("a delivery is smaller than 4 GiB");
            let mut frame = BytesMut::with_capacity(4 + bytes.len());
            frame.extend_from_slice(&length.to_le_bytes());
            frame.extend_from_slice(&bytes);
            Ok(frame.freeze())
        })
        .boxed()
}

/// The deliveries a stream of frames carries: the inverse of [`framed`].
pub(crate) struct Unframed {
    bytes: BoxStream<'static, schema::Result<Bytes>>,
    held: BytesMut,
    ready: VecDeque<Delivery>,
}

impl Unframed {
    /// Returns the deliveries the frames of `bytes` carry.
    pub(crate) fn new(bytes: BoxStream<'static, schema::Result<Bytes>>) -> Unframed {
        Unframed {
            bytes,
            held: BytesMut::new(),
            ready: VecDeque::new(),
        }
    }
}

impl Stream for Unframed {
    type Item = schema::Result<Delivery>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            if let Some(delivery) = this.ready.pop_front() {
                return Poll::Ready(Some(Ok(delivery)));
            }
            match ready!(this.bytes.poll_next_unpin(cx)) {
                Some(Ok(chunk)) => this.held.extend_from_slice(&chunk),
                Some(Err(error)) => return Poll::Ready(Some(Err(error))),
                None if this.held.is_empty() => return Poll::Ready(None),
                None => {
                    let cut = schema::Error::Retry("a delivery was cut short".into());
                    this.held.clear();
                    return Poll::Ready(Some(Err(cut)));
                }
            }
            while this.held.len() >= 4 {
                let length = u32::from_le_bytes(this.held[..4].try_into().expect("four bytes"));
                let length = usize::try_from(length).unwrap_or(usize::MAX);
                if this.held.len() < 4 + length {
                    break;
                }
                this.held.advance(4);
                let frame = this.held.split_to(length);
                match schema::decode(&frame) {
                    Ok(delivery) => this.ready.push_back(delivery),
                    Err(error) => return Poll::Ready(Some(Err(schema::Error::from(error)))),
                }
            }
        }
    }
}

/// What a forwarded append answers.
pub(crate) type Appended = std::result::Result<Offset, Conflict>;

/// Returns the answer of `applied` to an append.
///
/// # Errors
///
/// Returns [`Error::Unavailable`] if a body was released before its event was appended, so the
/// append may be asked again.
pub(crate) fn appended(applied: Applied) -> Result<Appended> {
    match applied {
        Applied::Appended(offset) => Ok(Ok(offset)),
        Applied::Conflict(conflict) => Ok(Err(conflict)),
        Applied::Released(hash) => Err(Error::unavailable(format!(
            "body {hash} was released before its event was appended"
        ))),
        Applied::Held(_) | Applied::Done => {
            Err(Error::Invalid("an append answered another command".into()))
        }
    }
}

#[cfg(test)]
mod tests {
    use futures::executor::block_on;
    use futures::stream;
    use schema::database::Offset;

    use super::*;

    #[test]
    fn deliveries_cross_a_stream_whatever_its_chunks() {
        let deliveries = [
            Delivery::Item(Item::Bookmark(Offset::from(3))),
            Delivery::End(Refusal::Invalid("no".into())),
        ];
        let bytes: Vec<u8> = block_on(framed(stream::iter(deliveries)).collect::<Vec<_>>())
            .into_iter()
            .flat_map(|chunk| chunk.expect("a frame").to_vec())
            .collect();
        let chunks = bytes
            .chunks(3)
            .map(|chunk| Ok(Bytes::copy_from_slice(chunk)));
        let read = block_on(
            Unframed::new(stream::iter(chunks.collect::<Vec<_>>()).boxed()).collect::<Vec<_>>(),
        );
        let read: Vec<Delivery> = read
            .into_iter()
            .map(|delivery| delivery.expect("a frame"))
            .collect();
        assert!(
            matches!(read[0], Delivery::Item(Item::Bookmark(offset)) if offset == Offset::from(3))
        );
        assert!(matches!(&read[1], Delivery::End(Refusal::Invalid(reason)) if reason == "no"));
    }

    #[test]
    fn a_denial_by_an_older_declaration_is_answered_again() {
        let denied = Refusal::Denied {
            author: Principal::Operator,
            topic: TopicName::from_static("test:notes@1"),
            how: Mode::Read,
            serial: 3,
        };
        assert!(matches!(
            denied.clone().error(Some(4)),
            Error::Unavailable(_)
        ));
        assert!(matches!(
            denied.clone().error(Some(3)),
            Error::Denied { .. }
        ));
        assert!(matches!(denied.error(None), Error::Denied { .. }));
    }
}
