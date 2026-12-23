//! Requests between kernels: one message, whose value is a [`Request`], answered by another, whose
//! value is an [`Answer`]. A member can make a kernel handle as many at once as its connection has
//! streams open.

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

/// The time a kernel is given to answer whether it can be reached.
const ANSWER: Duration = Duration::from_secs(30);

/// Returns whether the kernel `peer` answers within [`ANSWER`]. A refusal is an answer too.
pub(crate) async fn answers(endpoint: &net::Endpoint, peer: EndpointId, head: Head) -> bool {
    let request = Request {
        head,
        values: schema::encode(&Declared { after: None }),
    };
    let sent = endpoint.call(peer, Message::from(schema::encode(&request)));
    matches!(tokio::time::timeout(ANSWER, sent).await, Ok(Ok(_)))
}

pub(crate) struct Members(pub(crate) Weak<Inner>);

impl net::Members for Members {
    fn contains(&self, peer: EndpointId) -> bool {
        self.0.upgrade().is_some_and(|inner| inner.member(peer))
    }
}

/// Passes each request that arrives to the kernel `inner`. Once the endpoint closes or the kernel
/// is dropped, it ends each of them, so that the kernel lets go of what it kept for them as it
/// stops.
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

/// Returns the response to the request in `message`. A refusal is one for now if the request names
/// a newer declaration than the one `inner` applies, which may admit it.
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

pub(crate) fn encoded(answered: Result<Message>) -> Message {
    match answered {
        Ok(message) => Message {
            value: schema::encode(&Answer::Ok(message.value)),
            streams: message.streams,
        },
        Err(error) => Message::from(schema::encode(&Answer::Err(error))),
    }
}
