//! A request between kernels on `net`, and what the kernel's endpoint accepts.
//!
//! A request is one message: its value the postcard of its [`Head`] and its values, and its
//! streams the request's. Its answer is the postcard of the values, or of the target's error, and
//! the response's streams. Beside requests, the endpoint accepts the streams of the log's protocol,
//! from a member alone: a stream of the log's is from `log` of the host the
//! declaration lists with the peer's key, or from the operator.

use std::sync::Weak;

use identity::EndpointId;
use net::Incoming;
use schema::{Error, Name, Result, native};
use serde::{Deserialize, Serialize};
use tokio::task::JoinSet;

use crate::Message;
use crate::inner::Inner;

/// The head of a request: who sends it, and what of the target it reaches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Head {
    /// The component that sends it, of the sending kernel.
    pub(crate) sender: Name,
    /// The component it is for.
    pub(crate) target: Name,
    /// The interface of the target's it calls, as a world names it.
    pub(crate) interface: String,
    /// The function of the interface it calls.
    pub(crate) function: String,
}

/// A request as its message's bytes hold it.
#[derive(Debug, Serialize, Deserialize)]
struct Call {
    head: Head,
    /// The postcard of the values.
    values: Vec<u8>,
}

/// Sends `head` with `message`, its values and streams, to the kernel `peer` on `endpoint`, and
/// returns the response.
///
/// # Errors
///
/// Returns [`Error::Retry`] where the peer is unreachable or the connection is cut, and the
/// peer's error otherwise.
pub(crate) async fn call(
    endpoint: &net::Endpoint,
    peer: EndpointId,
    head: Head,
    message: Message,
) -> Result<Message> {
    let call = Call {
        head,
        values: message.value,
    };
    let sent = Message {
        value: schema::encode(&call),
        streams: message.streams,
    };
    let answer = endpoint.call(peer, sent).await?;
    let values: Result<Vec<u8>> = schema::decode(&answer.value)?;
    Ok(Message {
        value: values?,
        streams: answer.streams,
    })
}

/// Hands each request that arrives at `endpoint` to the kernel `inner`, with the peer's
/// principal, and each stream of the log's protocol from a member to its `log`. Returns once
/// the endpoint is closed or the kernel dropped, and ends each request and stream it handed on
/// then: what the kernel holds for them is released as it stops.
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
                answer,
            } => {
                handed.spawn(async move {
                    let answered = answered(&inner, peer, message).await;
                    drop(answer.send(answered));
                });
            }
            Incoming::BiStream { peer, alpn, stream } if inner.member(peer) => {
                if alpn == log::ALPN {
                    let from = inner.principal(peer, &Name::from_static(native::LOG));
                    let log = inner.natives.log.clone();
                    handed.spawn(async move { log.serve(from, stream).await });
                }
            }
            Incoming::BiStream { .. } => {}
        }
    }
}

/// Returns the answer of `inner` to the request `message` holds, from `peer`.
async fn answered(inner: &Inner, peer: EndpointId, message: Message) -> Message {
    let answered = match schema::decode::<Call>(&message.value) {
        Ok(Call { head, values }) => {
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
            value: schema::encode(&Ok::<_, Error>(message.value)),
            streams: message.streams,
        },
        Err(error) => Message::from(schema::encode(&Err::<Vec<u8>, _>(error))),
    }
}
