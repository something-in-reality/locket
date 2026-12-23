//! Requests between kernels over `net`, and the traffic the kernel's endpoint accepts.
//!
//! A request is one message. Its value is the postcard encoding of a [`Request`], which contains
//! the [`Head`] and the values, and its streams are the request's streams. The response's value
//! is the postcard encoding of an [`Answer`], which contains the values or the target's error, and
//! its streams are the response's streams. Both types are defined in `schema` ([`schema::wire`]).
//! The endpoint accepts connections only from members ([`Members`]): an endpoint whose key is
//! listed in the declaration the kernel applies, or the locket's key, which is the only member of
//! a kernel that has no declaration. A request is handled until it is answered or its sender
//! stops waiting, so the number of requests a member can make the kernel handle is bounded by the
//! streams its connection has open.
//!
//! A request's head carries the serial of the declaration its sender applies. A kernel whose own
//! declaration is older answers [`Error::Retry`] where it would answer [`Error::Reject`], so a
//! request that the newer declaration admits is retried until the receiver applies it.

use std::sync::Weak;
use std::time::Duration;

use identity::EndpointId;
use net::Incoming;
use schema::kernel::Declared;
use schema::wire::{Answer, Request};
pub(crate) use schema::wire::{Head, Sender};
use schema::{Error, Name, Result};
use tokio::task::JoinSet;

use crate::Message;
use crate::inner::Inner;
use crate::refused::Refused;

/// Sends `head` with `message`, which contains the values and streams, to the kernel `peer`, of
/// `host`, on `endpoint`, and returns the response.
///
/// # Errors
///
/// Returns [`Error::Retry`] if the peer is unreachable or the connection is cut, and the peer's
/// error otherwise.
pub(crate) async fn call(
    endpoint: &net::Endpoint,
    (host, peer): (&Name, EndpointId),
    head: Head,
    message: Message,
) -> Result<Message> {
    let request = Request {
        head,
        values: message.value,
    };
    let sent = Message {
        value: schema::encode(&request),
        streams: message.streams,
    };
    let answer = endpoint.call(peer, sent).await;
    let answer = answer.map_err(|source| Refused::Unreached {
        host: host.clone(),
        source,
    })?;
    let values: Answer = schema::decode(&answer.value)?;
    Ok(Message {
        value: values?,
        streams: answer.streams,
    })
}

/// The time a kernel is given to answer whether it can be reached ([`answers`]).
const ANSWER: Duration = Duration::from_secs(30);

/// Sends `head`, a request for the declarations that a kernel stores, to the kernel `peer` on
/// `endpoint`, and returns whether the peer answers within [`ANSWER`]. A refusal is an answer too:
/// the request reached the peer, and the peer reached this kernel.
pub(crate) async fn answers(endpoint: &net::Endpoint, peer: EndpointId, head: Head) -> bool {
    let request = Request {
        head,
        values: schema::encode(&Declared { after: None }),
    };
    let sent = endpoint.call(peer, Message::from(schema::encode(&request)));
    matches!(tokio::time::timeout(ANSWER, sent).await, Ok(Ok(_)))
}

/// The members of a kernel's locket, as listed by the declaration the kernel applies. The
/// kernel's endpoint accepts connections only from them.
pub(crate) struct Members(pub(crate) Weak<Inner>);

impl net::Members for Members {
    fn contains(&self, peer: EndpointId) -> bool {
        self.0.upgrade().is_some_and(|inner| inner.member(peer))
    }
}

/// Passes each request that arrives at `endpoint` to the kernel `inner`, with the peer's
/// caller. Returns once the endpoint is closed or the kernel is dropped, and then ends each
/// request it passed on, so the kernel releases the resources it kept for them as it stops.
pub(crate) async fn accept(inner: Weak<Inner>, endpoint: net::Endpoint) {
    let mut handed = JoinSet::new();
    while let Some(incoming) = endpoint.accept().await {
        while handed.try_join_next().is_some() {}
        let Some(inner) = inner.upgrade() else {
            return;
        };
        let Incoming {
            peer,
            message,
            mut responder,
        } = incoming;
        handed.spawn(async move {
            let answered = tokio::select! {
                answered = answered(&inner, peer, message) => answered,
                () = responder.cancelled() => return,
            };
            responder.respond(answered);
        });
    }
}

/// Returns the response of `inner` to the request in `message`, sent by `peer`: [`Error::Retry`]
/// in place of [`Error::Reject`] if the request's head names a newer declaration than the one
/// `inner` applies.
async fn answered(inner: &Inner, peer: EndpointId, message: Message) -> Message {
    encoded(match schema::decode::<Request>(&message.value) {
        Ok(Request { head, values }) => {
            let behind = inner.serial() < head.serial;
            let message = Message {
                value: values,
                streams: message.streams,
            };
            match inner.inbound(peer, head, message).await {
                Err(Error::Reject(reason)) if behind => Err(Error::Retry(format!(
                    "{reason}, by a declaration older than the sender's"
                ))),
                answered => answered,
            }
        }
        Err(error) => Err(Error::from(error)),
    })
}

/// Returns the message that carries the response `answered`.
pub(crate) fn encoded(answered: Result<Message>) -> Message {
    match answered {
        Ok(message) => Message {
            value: schema::encode(&Answer::Ok(message.value)),
            streams: message.streams,
        },
        Err(error) => Message::from(schema::encode(&Answer::Err(error))),
    }
}
