//! [`Endpoint`] on iroh or in memory, the [`Builder`] for an endpoint on iroh, the [`Members`]
//! an endpoint accepts connections from, and the traffic that arrives at it ([`Incoming`]).

use std::collections::BTreeSet;
use std::fmt;
use std::net::IpAddr;
use std::sync::Arc;

use futures::stream::BoxStream;

use identity::{EndpointId, RelayUrl, SecretKey};
use parking_lot::RwLock;
use tokio::sync::{Mutex, mpsc, oneshot};

use crate::iroh::Iroh;
#[cfg(feature = "test-utils")]
use crate::iroh::Loopback;
#[cfg(feature = "test-utils")]
use crate::memory::Port;
use crate::{Message, Result};

/// An endpoint for communication between kernels: either on iroh with a secret key, or on a
/// [`Network`](crate::Network) in memory. Clones share the endpoint.
///
/// On iroh, a message is one bidirectional QUIC stream, and each stream the message carries is a
/// separate unidirectional QUIC stream. Connecting to a peer times out after 30 seconds. The endpoint
/// uses the fastest of its relays, iroh's and the locket's, as its home relay, and resolves a
/// peer's id through each of them. No address is published.
///
/// It accepts connections only from members ([`Endpoint::admit`]), and from no peer until its
/// members are set.
#[derive(Clone)]
pub struct Endpoint(Kind);

/// The transport an endpoint runs on.
#[derive(Clone)]
enum Kind {
    Iroh(Arc<Iroh>),
    #[cfg(feature = "test-utils")]
    Memory(Port),
}

impl fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Endpoint").field(&self.id()).finish()
    }
}

/// A message that arrived at an endpoint, with the peer that sent it and the [`Responder`] that
/// sends its response.
///
/// # Examples
///
/// Answering each message with its own value, until the endpoint closes:
///
/// ```no_run
/// # async fn echo(endpoint: net::Endpoint) {
/// while let Some(net::Incoming { message, responder, .. }) = endpoint.accept().await {
///     responder.respond(net::Message::from(message.value));
/// }
/// # }
/// ```
#[derive(Debug)]
pub struct Incoming {
    /// The peer that sent the message.
    pub peer: EndpointId,
    /// The message.
    pub message: Message,
    /// Sends the response.
    pub responder: Responder,
}

/// Sends the response to one [`Incoming`] message. Dropping it unanswered ends the peer's call
/// with an error.
#[derive(Debug)]
pub struct Responder(oneshot::Sender<Message>);

impl Responder {
    /// Returns the responder whose response `answer` receives.
    pub(crate) fn new(answer: oneshot::Sender<Message>) -> Responder {
        Responder(answer)
    }

    /// Sends `response` to the peer as the message's response. A response to a peer that has
    /// stopped waiting for it ([`Responder::cancelled`]) is dropped, and so are its streams.
    pub fn respond(self, response: Message) {
        drop(self.0.send(response));
    }

    /// Returns once the peer has stopped waiting for the response: its call was dropped, or the
    /// connection that carried the message was cut. A handler stops then, as its response would
    /// be dropped.
    pub async fn cancelled(&mut self) {
        self.0.closed().await;
    }
}

/// The peers an endpoint accepts connections from: its members.
pub trait Members: Send + Sync + 'static {
    /// Returns whether `peer` is a member.
    fn contains(&self, peer: EndpointId) -> bool;
}

impl<F> Members for F
where
    F: Fn(EndpointId) -> bool + Send + Sync + 'static,
{
    fn contains(&self, peer: EndpointId) -> bool {
        self(peer)
    }
}

/// The members an endpoint accepts connections from. It contains no members until they are set.
/// Clones share the members.
#[derive(Clone, Default)]
pub(crate) struct Admission(Arc<RwLock<Option<Box<dyn Members>>>>);

impl fmt::Debug for Admission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Admission").finish_non_exhaustive()
    }
}

impl Admission {
    /// Sets the members to `members`.
    pub(crate) fn set(&self, members: impl Members) {
        *self.0.write() = Some(Box::new(members));
    }

    /// Returns whether `peer` is a member.
    pub(crate) fn contains(&self, peer: EndpointId) -> bool {
        let members = self.0.read();
        members
            .as_ref()
            .is_some_and(|members| members.contains(peer))
    }
}

/// The queue of arrivals that an endpoint returns, in order and one at a time. While one arrival
/// waits to be taken, later arrivals wait behind it. Clones share the queue.
#[derive(Debug, Clone)]
pub(crate) struct Inbox(Arc<Mutex<mpsc::Receiver<Incoming>>>);

impl Inbox {
    /// Returns the inbox and the sender that delivers arrivals to it.
    pub(crate) fn new() -> (mpsc::Sender<Incoming>, Inbox) {
        let (sender, receiver) = mpsc::channel(1);
        (sender, Inbox(Arc::new(Mutex::new(receiver))))
    }

    /// Returns the next arrival, or `None` once the endpoint is closed and every arrival has been
    /// taken.
    pub(crate) async fn next(&self) -> Option<Incoming> {
        self.0.lock().await.recv().await
    }
}

impl Endpoint {
    /// Returns a builder for an endpoint on iroh with the secret key `key`.
    pub fn builder(key: SecretKey) -> Builder {
        Builder {
            key,
            relay: None,
            port: None,
            #[cfg(feature = "test-utils")]
            loopback: None,
        }
    }

    /// Returns the endpoint on `port` of an in-memory network.
    #[cfg(feature = "test-utils")]
    pub(crate) fn memory(port: Port) -> Endpoint {
        Endpoint(Kind::Memory(port))
    }

    /// Closes the endpoint, like a machine that is powered off: it leaves the network, and every
    /// message in flight to or from it ends with an error. Its clones are closed too.
    pub async fn close(&self) {
        match &self.0 {
            Kind::Iroh(iroh) => iroh.close().await,
            #[cfg(feature = "test-utils")]
            Kind::Memory(port) => port.close(),
        }
    }

    /// Returns the endpoint's id.
    #[must_use]
    pub fn id(&self) -> EndpointId {
        match &self.0 {
            Kind::Iroh(iroh) => iroh.id(),
            #[cfg(feature = "test-utils")]
            Kind::Memory(port) => port.id(),
        }
    }

    /// Accepts connections only from the peers in `members`, replacing the previous members. A
    /// connection from a peer that is no longer a member is closed at its next message.
    pub fn admit(&self, members: impl Members) {
        match &self.0 {
            Kind::Iroh(iroh) => iroh.admit(members),
            #[cfg(feature = "test-utils")]
            Kind::Memory(port) => port.admit(members),
        }
    }

    /// Returns the endpoint's IP addresses. On iroh, these are the addresses of its interfaces and
    /// the addresses its relays observe it at, which are public if it is reachable from the
    /// internet. In memory, these are the addresses it joined the network with.
    #[must_use]
    pub fn addresses(&self) -> BTreeSet<IpAddr> {
        match &self.0 {
            Kind::Iroh(iroh) => iroh.addresses(),
            #[cfg(feature = "test-utils")]
            Kind::Memory(port) => port.addresses().clone(),
        }
    }

    /// Returns a stream of [`Endpoint::addresses`]: the current addresses, then each change. The
    /// stream ends once the last clone of the endpoint is dropped.
    pub fn watch_addresses(&self) -> BoxStream<'static, BTreeSet<IpAddr>> {
        match &self.0 {
            Kind::Iroh(iroh) => iroh.watch_addresses(),
            #[cfg(feature = "test-utils")]
            Kind::Memory(port) => {
                use futures::StreamExt as _;
                let current = futures::stream::once(std::future::ready(port.addresses().clone()));
                current.chain(futures::stream::pending()).boxed()
            }
        }
    }

    /// Sends `message` to `peer` and returns the response.
    ///
    /// # Errors
    ///
    /// - [`Error::Connect`](crate::Error::Connect), [`Error::TimedOut`](crate::Error::TimedOut)
    ///   and [`Error::Unreachable`](crate::Error::Unreachable) if the peer is not reached.
    /// - [`Error::Refused`](crate::Error::Refused) if this endpoint is not one of the peer's
    ///   members.
    /// - [`Error::Cut`](crate::Error::Cut) if the connection is cut before the response.
    /// - [`Error::Limit`](crate::Error::Limit) and [`Error::Decode`](crate::Error::Decode) if
    ///   the message or its response exceeds a limit or is not a valid frame.
    pub async fn call(&self, peer: EndpointId, message: Message) -> Result<Message> {
        match &self.0 {
            Kind::Iroh(iroh) => iroh.call(peer, message).await,
            #[cfg(feature = "test-utils")]
            Kind::Memory(port) => port.call(peer, message).await,
        }
    }

    /// Returns the next message that arrives from a member. Returns `None` once the endpoint is closed. Concurrent callers each receive a
    /// different arrival. Arrivals wait until a caller takes them.
    pub async fn accept(&self) -> Option<Incoming> {
        match &self.0 {
            Kind::Iroh(iroh) => iroh.accept().await,
            #[cfg(feature = "test-utils")]
            Kind::Memory(port) => port.accept().await,
        }
    }
}

/// A builder for an [`Endpoint`] on iroh.
#[must_use]
pub struct Builder {
    pub(crate) key: SecretKey,
    pub(crate) relay: Option<RelayUrl>,
    pub(crate) port: Option<u16>,
    #[cfg(feature = "test-utils")]
    pub(crate) loopback: Option<Loopback>,
}

impl fmt::Debug for Builder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Builder")
            .field("id", &self.key.public())
            .field("relay", &self.relay)
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

impl Builder {
    /// Adds `relay`, if it is `Some`, to iroh's relays as a candidate home relay.
    pub fn relay(self, relay: Option<RelayUrl>) -> Builder {
        Builder { relay, ..self }
    }

    /// Binds UDP port `port` on IPv4 if it is `Some`, as a host's endpoint binds the port its
    /// firewall opens. If it is `None`, binds any port the system picks.
    pub fn port(self, port: Option<u16>) -> Builder {
        Builder { port, ..self }
    }

    /// Binds only on loopback, with no relay, and discovers the other endpoints of `loopback`
    /// and is discovered by them.
    #[cfg(feature = "test-utils")]
    pub fn loopback(self, loopback: &Loopback) -> Builder {
        Builder {
            loopback: Some(loopback.clone()),
            ..self
        }
    }

    /// Binds the endpoint.
    ///
    /// # Errors
    ///
    /// [`Error::Bind`](crate::Error::Bind) if the endpoint cannot bind, for example because
    /// another socket is bound to its port.
    pub async fn bind(self) -> Result<Endpoint> {
        let iroh = Iroh::bind(self).await?;
        Ok(Endpoint(Kind::Iroh(Arc::new(iroh))))
    }
}

#[cfg(test)]
#[cfg(feature = "test-utils")]
mod tests {
    use std::assert_matches;
    use std::time::Duration;

    use bytes::Bytes;
    use futures::StreamExt as _;
    use identity::SecretKey;
    use tokio::time::timeout;

    use super::*;
    use crate::iroh::{SLOT, WINDOW};
    use crate::{Error, FRAME, Network};

    /// The longest a test waits on one step, in real time: a step on loopback takes milliseconds.
    const STEP: Duration = Duration::from_secs(10);

    /// Returns two endpoints of each network, in memory and on iroh over loopback, of which the
    /// second admits the first.
    async fn pairs() -> [(Endpoint, Endpoint); 2] {
        let key = |byte| SecretKey::from_bytes(&[byte; 32]);
        let network = Network::new(0);
        let memory = [1, 2].map(|byte| network.endpoint(key(byte).public(), BTreeSet::new()));
        let loopback = Loopback::default();
        let mut iroh = Vec::new();
        for byte in [1, 2] {
            let bound = timeout(
                STEP,
                Endpoint::builder(key(byte)).loopback(&loopback).bind(),
            );
            let bound = bound.await.expect("the endpoint binds in time");
            iroh.push(bound.expect("the endpoint binds"));
        }
        let [a, b] = memory;
        let [c, d]: [Endpoint; 2] = iroh.try_into().expect("two endpoints are bound");
        let pairs = [(a, b), (c, d)];
        for (a, b) in &pairs {
            let member = a.id();
            b.admit(move |peer| peer == member);
        }
        pairs
    }

    /// Answers the first message `b` receives with the message that `answer` returns for it.
    fn answering(b: &Endpoint, answer: impl FnOnce(Message) -> Option<Message> + Send + 'static) {
        let b = b.clone();
        tokio::spawn(async move {
            let incoming = b.accept().await.expect("a message arrives");
            if let Some(answered) = answer(incoming.message) {
                incoming.responder.respond(answered);
            }
        });
    }

    #[tokio::test]
    async fn a_caller_that_stops_waiting_cancels_the_handler() {
        for (a, b) in pairs().await {
            let calling = tokio::spawn({
                let (a, b) = (a.clone(), b.id());
                async move { a.call(b, Message::from(vec![1])).await }
            });
            let incoming = timeout(STEP, b.accept()).await;
            let mut incoming = incoming
                .expect("the message arrives in time")
                .expect("the message arrives");
            calling.abort();
            let cancelled = timeout(STEP, incoming.responder.cancelled()).await;
            cancelled.expect("the handler is cancelled in time");
        }
    }

    #[tokio::test]
    async fn a_message_whose_head_is_longer_than_a_frame_is_refused() {
        for (a, b) in pairs().await {
            let refused = timeout(STEP, a.call(b.id(), Message::from(vec![0; FRAME]))).await;
            let refused = refused.expect("the message is refused in time");
            assert_matches!(refused, Err(Error::Limit { limit: FRAME }));
        }
    }

    #[tokio::test]
    async fn a_message_declaring_more_streams_than_a_connections_window_holds_is_refused() {
        let streams = WINDOW / SLOT + 1;
        for (a, b) in pairs().await {
            let message = Message {
                value: Vec::new(),
                streams: (0..streams)
                    .map(|_| futures::stream::empty().boxed())
                    .collect(),
            };
            let refused = timeout(STEP, a.call(b.id(), message)).await;
            let refused = refused.expect("the message is refused in time");
            assert_matches!(refused, Err(Error::Limit { limit }) if limit == WINDOW as usize);
        }
    }

    #[tokio::test]
    async fn a_response_longer_than_a_frame_is_refused_for_good_and_none_ends_the_call_cut() {
        for (a, b) in pairs().await {
            answering(&b, |_| Some(Message::from(vec![0; FRAME])));
            let long = timeout(STEP, a.call(b.id(), Message::from(vec![1]))).await;
            let long = long.expect("the call ends in time");
            assert_matches!(long, Err(Error::Limit { limit: FRAME }));
            answering(&b, |_| None);
            let none = timeout(STEP, a.call(b.id(), Message::from(vec![2]))).await;
            let none = none.expect("the call ends in time");
            assert_matches!(none, Err(Error::Cut(_)));
        }
    }

    #[tokio::test]
    async fn a_stream_ends_at_its_first_error() {
        for (a, b) in pairs().await {
            let (read, chunks) = oneshot::channel();
            answering(&b, move |mut message| {
                let stream = message.streams.remove(0);
                tokio::spawn(async move { drop(read.send(stream.collect::<Vec<_>>().await)) });
                Some(Message::from(Vec::new()))
            });
            let ended = schema::Error::Reject("refused".into());
            let written = [
                Ok(Bytes::from_static(b"before")),
                Err(ended.clone()),
                Ok(Bytes::from_static(b"after")),
            ];
            let message = Message {
                value: Vec::new(),
                streams: vec![futures::stream::iter(written).boxed()],
            };
            let called = timeout(STEP, a.call(b.id(), message)).await;
            assert_matches!(called, Ok(Ok(_)), "the call is answered in time");
            let chunks = timeout(STEP, chunks).await;
            let chunks = chunks
                .expect("the stream is read in time")
                .expect("the stream is read");
            assert_eq!(chunks, [Ok(Bytes::from_static(b"before")), Err(ended)]);
        }
    }

    #[tokio::test]
    async fn an_endpoint_that_closed_reaches_no_peer_for_now() {
        for (a, b) in pairs().await {
            a.close().await;
            let called = timeout(STEP, a.call(b.id(), Message::from(vec![1]))).await;
            assert_matches!(
                called,
                Ok(Err(error)) if schema::Transient::is_transient(&error),
                "the call fails in time"
            );
        }
    }

    #[tokio::test]
    async fn a_stream_its_reader_drops_is_dropped_by_its_writer_while_it_has_nothing_to_write() {
        for (a, b) in pairs().await {
            let (kept, dropped) = oneshot::channel::<()>();
            let idle = futures::stream::pending().map(move |chunk: schema::Result<Bytes>| {
                let _kept = &kept;
                chunk
            });
            answering(&b, |message| {
                drop(message.streams);
                Some(Message::from(Vec::new()))
            });
            let message = Message {
                value: Vec::new(),
                streams: vec![idle.boxed()],
            };
            let called = timeout(STEP, a.call(b.id(), message)).await;
            assert_matches!(called, Ok(Ok(_)), "the call is answered in time");
            let dropped = timeout(STEP, dropped).await;
            assert_matches!(dropped, Ok(Err(_)), "the writer drops the stream in time");
        }
    }

    #[tokio::test]
    async fn a_streams_chunks_arrive_as_frames_none_empty() {
        for (a, b) in pairs().await {
            let (read, chunks) = oneshot::channel();
            answering(&b, move |mut message| {
                let stream = message.streams.remove(0);
                tokio::spawn(async move {
                    let lengths: Vec<_> =
                        stream.map(|chunk| chunk.map(|c| c.len())).collect().await;
                    drop(read.send(lengths));
                });
                Some(Message::from(Vec::new()))
            });
            let chunks_sent = [Bytes::new(), Bytes::from(vec![7; FRAME + 1]), Bytes::new()];
            let stream = futures::stream::iter(chunks_sent.map(Ok)).boxed();
            let message = Message {
                value: Vec::new(),
                streams: vec![stream],
            };
            let called = timeout(STEP, a.call(b.id(), message)).await;
            assert_matches!(called, Ok(Ok(_)), "the call is answered in time");
            let lengths = timeout(STEP, chunks).await;
            let lengths = lengths
                .expect("the stream is read in time")
                .expect("the stream is read");
            assert_eq!(lengths, [Ok(FRAME), Ok(1)]);
        }
    }
}
