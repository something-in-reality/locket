//! [`Wire`]: the runtime's wire over a [`net::Endpoint`].
//!
//! A request is one message: its bytes the postcard of its head and its values, and its streams
//! the request's. Its answer is the postcard of the values, or of the target's error, and the
//! response's streams. A stream that ends with an error ends with the postcard of the error, and
//! iroh-blobs' protocol is a protocol of the endpoint, whose streams reach a member alone.

use futures::StreamExt as _;
use futures::future::BoxFuture;
use identity::EndpointId;
use runtime::wire::{Inbound, Request};
use runtime::{Message, Pipe};
use schema::{Error, Report, Result};
use serde::{Deserialize, Serialize};

/// The ALPNs of the protocols beside requests: iroh-blobs'.
const ALPNS: &[&[u8]] = &[iroh_blobs::ALPN];

/// The runtime's wire over an endpoint.
#[derive(Debug)]
pub(crate) struct Wire(pub(crate) net::Endpoint);

/// A request as its message's bytes hold it.
#[derive(Debug, Serialize, Deserialize)]
struct Call {
    request: Request,
    /// The postcard of the values.
    values: Vec<u8>,
}

impl runtime::Wire for Wire {
    fn id(&self) -> EndpointId {
        self.0.id()
    }

    fn listen(&self, inbound: Inbound) {
        self.0.serve(Serving(inbound));
    }

    fn call(
        &self,
        peer: EndpointId,
        request: Request,
        message: Message<Vec<u8>>,
    ) -> BoxFuture<'static, Result<Message<Vec<u8>>>> {
        let endpoint = self.0.clone();
        Box::pin(async move {
            let call = Call {
                request,
                values: message.value,
            };
            let sent = net::Message {
                bytes: schema::encode(&call),
                streams: message.streams.into_iter().map(outward).collect(),
            };
            let answer = endpoint.call(peer, sent).await.map_err(error)?;
            let values: Result<Vec<u8>> = schema::decode(&answer.bytes)?;
            Ok(Message {
                value: values?,
                streams: answer.streams.into_iter().map(inward).collect(),
            })
        })
    }

    fn blobs(&self, peer: EndpointId) -> BoxFuture<'static, Result<runtime::Stream>> {
        let endpoint = self.0.clone();
        Box::pin(async move {
            let stream = endpoint.open(peer, iroh_blobs::ALPN).await.map_err(error)?;
            Ok(runtime::Stream {
                send: stream.send,
                recv: stream.recv,
            })
        })
    }
}

/// The endpoint's handler: each request handed to the runtime, and each stream of iroh-blobs'
/// protocol from a member to the host's store.
struct Serving(Inbound);

impl net::Handler for Serving {
    fn alpns(&self) -> &'static [&'static [u8]] {
        ALPNS
    }

    fn call(&self, peer: EndpointId, message: net::Message) -> BoxFuture<'static, net::Message> {
        let inbound = self.0.clone();
        Box::pin(async move {
            let answered = match schema::decode::<Call>(&message.bytes) {
                Ok(Call { request, values }) => {
                    let message = Message {
                        value: values,
                        streams: message.streams.into_iter().map(inward).collect(),
                    };
                    inbound.request(peer, request, message).await
                }
                Err(error) => Err(error),
            };
            match answered {
                Ok(message) => net::Message {
                    bytes: schema::encode(&Ok::<_, Error>(message.value)),
                    streams: message.streams.into_iter().map(outward).collect(),
                },
                Err(error) => net::Message {
                    bytes: schema::encode(&Err::<Vec<u8>, _>(error)),
                    streams: Vec::new(),
                },
            }
        })
    }

    fn member(&self, peer: EndpointId) -> bool {
        self.0.member(peer)
    }

    fn open(&self, _: EndpointId, _: &[u8], stream: net::Stream) -> BoxFuture<'static, ()> {
        let inbound = self.0.clone();
        let stream = runtime::Stream {
            send: stream.send,
            recv: stream.recv,
        };
        Box::pin(async move { inbound.blobs(stream).await })
    }
}

/// Returns `pipe` as the endpoint carries it: an error it ends with as its postcard.
fn outward(pipe: Pipe) -> net::Pipe {
    Box::pin(pipe.map(|chunk| chunk.map_err(|ended| net::Error::Ended(schema::encode(&ended)))))
}

/// Returns `pipe` as the runtime reads it: an error its writer ended it with as that error, and
/// the endpoint's as [`error`] states it.
fn inward(pipe: net::Pipe) -> Pipe {
    Box::pin(pipe.map(|chunk| chunk.map_err(error)))
}

/// Returns `error` of the endpoint as a request's: the error a stream's writer ended it with,
/// [`Error::Retry`] where it is transient, and [`Error::Reject`] otherwise.
fn error(error: net::Error) -> Error {
    match error {
        net::Error::Ended(bytes) => {
            schema::decode(&bytes).unwrap_or_else(|undecodable| undecodable)
        }
        error if error.is_transient() => Error::Retry(Report::new(&error).to_string()),
        error => Error::Reject(Report::new(&error).to_string()),
    }
}
