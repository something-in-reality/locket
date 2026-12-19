//! The requests between the instances of `database` on different hosts, on
//! `locket:database/peer`: each function's name, its values and its answer, and the way a
//! subscription's items travel as the bytes of a stream. They forward an author's operations to
//! the primary, and replicate the primary's events and bodies to its followers.
//!
//! A request's value is the postcard of its type here, and its answer's value the postcard of a
//! `Result` whose error is a [`Refusal`]. A body travels as a stream of the message, in the order
//! of the puts that carry one. A subscription's items travel as the frames of a stream
//! ([`net::framed`]), each a [`Delivery`].

use bytes::Bytes;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use kernel::Handle;
use net::Message;
use schema::database::{Hash, Item, Offset, Put, Record, Start};
use schema::declaration::Mode;
use schema::{Name, Principal, TopicName, interface};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::admit::Invalid;
use crate::error::{Error, Result};

/// The requests of `locket:database/peer` an instance sends through its kernel.
pub(crate) trait Peers {
    /// Sends `message`, the values of the request `function`, to the instance on `host`, and
    /// returns the response.
    fn request(
        &self,
        host: &Name,
        function: &'static str,
        message: Message,
    ) -> BoxFuture<'static, schema::Result<Message>>;
}

impl Peers for Handle {
    fn request(
        &self,
        host: &Name,
        function: &'static str,
        message: Message,
    ) -> BoxFuture<'static, schema::Result<Message>> {
        let (kernel, host) = (self.clone(), host.clone());
        Box::pin(async move {
            let peer = interface::database::PEER;
            kernel.send(&host, peer, function, message).await
        })
    }
}

/// The functions of `locket:database/peer`.
pub(crate) mod function {
    /// An author's append, to the primary.
    pub(crate) const APPEND: &str = "append";
    /// An author's subscription, to the primary.
    pub(crate) const SUBSCRIBE: &str = "subscribe";
    /// An author's read of a body, to the primary.
    pub(crate) const READ: &str = "read";
    /// The events after an offset, then each batch appended, to a follower from the primary.
    pub(crate) const FOLLOW: &str = "follow";
    /// A body by its hash, to a follower from the primary.
    pub(crate) const FETCH: &str = "fetch";
    /// The offset of the last event a follower holds, to the primary.
    pub(crate) const OFFSET: &str = "offset";
}

/// An author's append, forwarded to the primary: each put says whether it carries a body, whose
/// bytes are the message's streams in order.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Append {
    pub(crate) author: Principal,
    pub(crate) batch: Vec<Put<()>>,
}

/// An author's subscription, forwarded to the primary. A resumed subscription starts after the
/// last offset its author read.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Subscribe {
    pub(crate) author: Principal,
    pub(crate) topic: TopicName,
    pub(crate) key: Option<String>,
    pub(crate) start: Start,
}

/// An author's read of a body, forwarded to the primary.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Read {
    pub(crate) author: Principal,
    pub(crate) hash: Hash,
}

/// A follower's request for the events after `after`, where `at` is its own event at `after`:
/// the stream ends at the first bookmark if the primary holds fewer, and with
/// [`Refusal::Diverged`] if the primary holds another event there.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Follow {
    pub(crate) after: Offset,
    pub(crate) at: Option<Record>,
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
    Invalid(Invalid),
    Unnamed(Hash),
    Body(schema::Error),
    Store(String),
    /// The follower's event at this offset differs from the primary's.
    Diverged(Offset),
}

impl Refusal {
    /// Returns `error` as a refusal by the declaration of `serial`.
    pub(crate) fn of(error: &Error, serial: u64) -> Refusal {
        let report = schema::Report::new(error).to_string();
        match error {
            Error::Unavailable(_)
            | Error::Behind { .. }
            | Error::Moved { .. }
            | Error::Bucket { .. }
            | Error::Topic(_) => Refusal::Unavailable(report),
            Error::Denied { author, topic, how } => Refusal::Denied {
                author: author.clone(),
                topic: topic.clone(),
                how: *how,
                serial,
            },
            Error::Invalid(invalid) => Refusal::Invalid(*invalid),
            Error::Unnamed(hash) => Refusal::Unnamed(*hash),
            Error::Body(error) => Refusal::Body(error.clone()),
            Error::Store(_) | Error::Corrupt(_) => Refusal::Store(report),
            Error::Diverged { offset } => Refusal::Diverged(*offset),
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
            Refusal::Invalid(invalid) => Error::Invalid(invalid),
            Refusal::Unnamed(hash) => Error::Unnamed(hash),
            Refusal::Body(error) => Error::Body(error),
            Refusal::Store(reason) => Error::Store(std::io::Error::other(reason)),
            Refusal::Diverged(offset) => Error::Diverged { offset },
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_denial_by_an_older_declaration_is_answered_again() {
        let denied = Refusal::Denied {
            author: Principal::Operator,
            topic: TopicName::from_static("test.notes.v1"),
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
