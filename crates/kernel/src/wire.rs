//! Requests between kernels over `net`, and the traffic the kernel's endpoint accepts.
//!
//! A request is one message. Its value is the postcard encoding of a [`Request`], which contains
//! the [`Head`] and the values, and its streams are the request's streams. The response's value
//! is the postcard encoding of an [`Answer`], which contains the values or the target's error, and
//! its streams are the response's streams. Both types are defined in `schema` ([`schema::wire`]).
//! In addition to requests, the endpoint accepts streams of the log's protocol. A log stream
//! comes either from `log` on the host that the declaration lists with the peer's key, or from
//! the operator.
//!
//! The endpoint accepts connections only from members ([`Members`]): an endpoint whose key is
//! listed in the declaration the kernel applies, or the locket's key, which is the only member of
//! a kernel that has no declaration. A request is handled until it is answered or its sender
//! stops waiting, so the number of requests a member can make the kernel handle is bounded by the
//! streams its connection has open.

use std::sync::Weak;

use identity::EndpointId;
use net::Incoming;
pub(crate) use schema::wire::Head;
use schema::wire::{Answer, Request};
use schema::{Error, Name, Result, native};
use tokio::task::JoinSet;

use crate::Message;
use crate::inner::Inner;

/// Sends `head` with `message`, which contains the values and streams, to the kernel `peer` on
/// `endpoint`, and returns the response.
///
/// # Errors
///
/// Returns [`Error::Retry`] if the peer is unreachable or the connection is cut, and the peer's
/// error otherwise.
pub(crate) async fn call(
    endpoint: &net::Endpoint,
    peer: EndpointId,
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
    let answer = endpoint.call(peer, sent).await?;
    let values: Answer = schema::decode(&answer.value)?;
    Ok(Message {
        value: values?,
        streams: answer.streams,
    })
}

/// The members of a kernel's locket, as listed by the declaration the kernel applies. The
/// kernel's endpoint accepts connections only from them.
pub(crate) struct Members(pub(crate) Weak<Inner>);

impl net::Members for Members {
    fn contains(&self, peer: EndpointId) -> bool {
        let kernel = Name::from_static(native::KERNEL);
        let inner = self.0.upgrade();
        inner.is_some_and(|inner| inner.principal(peer, &kernel).is_some())
    }
}

/// Passes each request that arrives at `endpoint` to the kernel `inner`, with the peer's
/// principal, and each stream of the log's protocol to the kernel's `log`. Returns once the
/// endpoint is closed or the kernel is dropped, and then ends each request and stream it passed
/// on, so the kernel releases the resources it kept for them as it stops.
pub(crate) async fn accept(inner: Weak<Inner>, endpoint: net::Endpoint) {
    let mut handed = JoinSet::new();
    while let Some(incoming) = endpoint.accept().await {
        while handed.try_join_next().is_some() {}
        let Some(inner) = inner.upgrade() else {
            return;
        };
        match incoming {
            Incoming::Message {
                peer,
                message,
                mut answer,
            } => {
                handed.spawn(async move {
                    let answered = tokio::select! {
                        answered = answered(&inner, peer, message) => Some(answered),
                        () = answer.closed() => None,
                    };
                    if let Some(answered) = answered {
                        drop(answer.send(answered));
                    }
                });
            }
            Incoming::BiStream { peer, alpn, stream } if alpn == log::ALPN => {
                if let Some(from) = inner.principal(peer, &Name::from_static(native::LOG)) {
                    let log = inner.natives.log.clone();
                    handed.spawn(async move { log.serve(from, stream).await });
                }
            }
            Incoming::BiStream { .. } => {}
        }
    }
}

/// Returns the response of `inner` to the request in `message`, sent by `peer`.
async fn answered(inner: &Inner, peer: EndpointId, message: Message) -> Message {
    let answered = match schema::decode::<Request>(&message.value) {
        Ok(Request { head, values }) => {
            let message = Message {
                value: values,
                streams: message.streams,
            };
            inner.inbound(peer, head, message).await
        }
        Err(error) => Err(Error::from(error)),
    };
    match answered {
        Ok(message) => Message {
            value: schema::encode(&Answer::Ok(message.value)),
            streams: message.streams,
        },
        Err(error) => Message::from(schema::encode(&Answer::Err(error))),
    }
}
