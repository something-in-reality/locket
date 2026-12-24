//! [`Endpoint`], on iroh or in memory, and what arrives at it.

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
use crate::memory::Port;
use crate::{Message, Result};

/// An endpoint for communication between kernels: on iroh with a secret key, or on a
/// [`Network`](crate::Network) in memory. Clones share it. It accepts no peer until its members are
/// set ([`Endpoint::admit`]), and publishes no address: a peer is found through its relays.
#[derive(Clone)]
pub struct Endpoint(Kind);

#[derive(Clone)]
enum Kind {
    Iroh(Arc<Iroh>),
    Memory(Port),
}

impl fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Endpoint").field(&self.id()).finish()
    }
}

/// A message that arrived, the peer that sent it, and what sends its response.
#[derive(Debug)]
pub struct Incoming {
    pub peer: EndpointId,
    pub message: Message,
    pub responder: Responder,
}

/// Sends the response to one [`Incoming`] message. Dropping it unanswered ends the peer's call with
/// an error.
#[derive(Debug)]
pub struct Responder(oneshot::Sender<Message>);

impl Responder {
    pub(crate) fn new(answer: oneshot::Sender<Message>) -> Responder {
        Responder(answer)
    }

    /// Sends `response` to the peer, or drops it with its streams if the peer has stopped waiting.
    pub fn respond(self, response: Message) {
        drop(self.0.send(response));
    }

    /// Returns once the peer has stopped waiting for the response, or the connection was cut.
    pub async fn cancelled(&mut self) {
        self.0.closed().await;
    }
}

/// The peers an endpoint accepts connections from.
pub trait Members: Send + Sync + 'static {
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

/// Contains no members until they are set. Clones share the members.
#[derive(Clone, Default)]
pub(crate) struct Admission(Arc<RwLock<Option<Box<dyn Members>>>>);

impl fmt::Debug for Admission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Admission").finish_non_exhaustive()
    }
}

impl Admission {
    pub(crate) fn set(&self, members: impl Members) {
        *self.0.write() = Some(Box::new(members));
    }

    pub(crate) fn contains(&self, peer: EndpointId) -> bool {
        let members = self.0.read();
        members
            .as_ref()
            .is_some_and(|members| members.contains(peer))
    }
}

/// The arrivals, one at a time: while one waits to be taken, later ones wait behind it.
#[derive(Debug, Clone)]
pub(crate) struct Inbox(Arc<Mutex<mpsc::Receiver<Incoming>>>);

impl Inbox {
    pub(crate) fn new() -> (mpsc::Sender<Incoming>, Inbox) {
        let (sender, receiver) = mpsc::channel(1);
        (sender, Inbox(Arc::new(Mutex::new(receiver))))
    }

    /// Returns `None` once the endpoint is closed and every arrival has been taken.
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
            #[cfg(feature = "test-utils")]
            given: BTreeSet::new(),
        }
    }

    pub(crate) fn memory(port: Port) -> Endpoint {
        Endpoint(Kind::Memory(port))
    }

    /// Closes the endpoint and its clones, like a machine that is powered off: every message in
    /// flight to or from it ends with an error.
    pub async fn close(&self) {
        match &self.0 {
            Kind::Iroh(iroh) => iroh.close().await,
            Kind::Memory(port) => port.close(),
        }
    }

    /// Returns the endpoint's id.
    #[must_use]
    pub fn id(&self) -> EndpointId {
        match &self.0 {
            Kind::Iroh(iroh) => iroh.id(),
            Kind::Memory(port) => port.id(),
        }
    }

    /// Accepts connections only from the peers in `members`. One from a peer that is no longer a
    /// member is closed at its next message.
    pub fn admit(&self, members: impl Members) {
        match &self.0 {
            Kind::Iroh(iroh) => iroh.admit(members),
            Kind::Memory(port) => port.admit(members),
        }
    }

    /// Uses `relay`, if it is `Some`, beside iroh's relays, in place of any before.
    pub async fn relay(&self, relay: Option<RelayUrl>) {
        match &self.0 {
            Kind::Iroh(iroh) => iroh.relay(relay.as_ref()).await,
            Kind::Memory(port) => port.relay(relay),
        }
    }

    /// Returns the endpoint's IP addresses: on iroh, those of its interfaces, and those its relays
    /// observe it at, which are public if it is reachable from the internet.
    #[must_use]
    pub fn addresses(&self) -> BTreeSet<IpAddr> {
        match &self.0 {
            Kind::Iroh(iroh) => iroh.addresses(),
            Kind::Memory(port) => port.addresses().clone(),
        }
    }

    /// Returns a stream of [`Endpoint::addresses`]: the current addresses, then each change.
    pub fn watch_addresses(&self) -> BoxStream<'static, BTreeSet<IpAddr>> {
        match &self.0 {
            Kind::Iroh(iroh) => iroh.watch_addresses(),
            Kind::Memory(port) => {
                use futures::StreamExt as _;
                let current = futures::stream::once(std::future::ready(port.addresses().clone()));
                current.chain(futures::stream::pending()).boxed()
            }
        }
    }

    /// Sends `message` to `peer` and returns the response.
    pub async fn call(&self, peer: EndpointId, message: Message) -> Result<Message> {
        match &self.0 {
            Kind::Iroh(iroh) => iroh.call(peer, message).await,
            Kind::Memory(port) => port.call(peer, message).await,
        }
    }

    /// Returns whether `peer` answers. One that did within the last second is not asked.
    pub async fn answers(&self, peer: EndpointId) -> bool {
        match &self.0 {
            Kind::Iroh(iroh) => iroh.answers(peer).await,
            Kind::Memory(port) => port.answers(peer).await,
        }
    }

    /// Returns the next message that arrives from a member, or `None` once the endpoint is closed.
    /// Of concurrent callers, each receives a different one.
    pub async fn accept(&self) -> Option<Incoming> {
        match &self.0 {
            Kind::Iroh(iroh) => iroh.accept().await,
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
    #[cfg(feature = "test-utils")]
    pub(crate) given: BTreeSet<IpAddr>,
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

    /// Binds UDP port `port` on IPv4, or any port the system picks if it is `None`.
    pub fn port(self, port: Option<u16>) -> Builder {
        Builder { port, ..self }
    }

    /// Binds only on loopback, with no relay. The endpoints of `loopback` find each other.
    #[cfg(feature = "test-utils")]
    pub fn loopback(self, loopback: &Loopback) -> Builder {
        Builder {
            loopback: Some(loopback.clone()),
            ..self
        }
    }

    /// Counts `addresses` among [`Endpoint::addresses`], as on a machine that has them. No other
    /// endpoint is told of them.
    #[cfg(feature = "test-utils")]
    pub fn addresses(self, addresses: impl IntoIterator<Item = IpAddr>) -> Builder {
        Builder {
            given: addresses.into_iter().collect(),
            ..self
        }
    }

    /// Binds the endpoint.
    pub async fn bind(self) -> Result<Endpoint> {
        let iroh = Iroh::bind(self).await?;
        Ok(Endpoint(Kind::Iroh(Arc::new(iroh))))
    }
}

#[cfg(test)]
#[cfg(feature = "test-utils")]
pub(crate) mod tests {
    use std::assert_matches;
    use std::panic::Location;
    use std::time::Duration;

    use bytes::Bytes;
    use futures::{FutureExt as _, StreamExt as _};
    use identity::SecretKey;
    use tokio::time::timeout;

    use super::*;
    use crate::iroh::{SLOT, WINDOW};
    use crate::{Error, FRAME, Network};

    /// Panics after ten seconds of real time, naming its caller: a step on loopback takes
    /// milliseconds.
    #[track_caller]
    pub(crate) fn soon<F: Future>(step: F) -> impl Future<Output = F::Output> {
        let caller = Location::caller();
        let step = timeout(Duration::from_secs(10), step);
        step.map(move |ended| {
            ended.unwrap_or_else(|_| panic!("the step at {caller} takes too long"))
        })
    }

    /// Returns two endpoints of each network, in memory and on iroh over loopback, of which the
    /// second admits the first.
    async fn pairs() -> [(Endpoint, Endpoint); 2] {
        let key = |byte| SecretKey::from_bytes(&[byte; 32]);
        let network = Network::new(0);
        let memory = [1, 2].map(|byte| network.endpoint(key(byte).public(), BTreeSet::new()));
        let loopback = Loopback::default();
        let mut iroh = Vec::new();
        for byte in [1, 2] {
            let builder = Endpoint::builder(key(byte)).loopback(&loopback);
            iroh.push(soon(builder.bind()).await.expect("the endpoint binds"));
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
            let mut incoming = soon(b.accept()).await.expect("the message arrives");
            calling.abort();
            soon(incoming.responder.cancelled()).await;
        }
    }

    #[tokio::test]
    async fn a_peer_is_refused_unless_it_is_a_member_as_it_calls() {
        for (a, b) in pairs().await {
            let peer = a.id();
            for member in [false, true, false] {
                b.admit(move |id| member && id == peer);
                if member {
                    answering(&b, Some);
                }
                let called = soon(a.call(b.id(), Message::from(vec![1]))).await;
                if member {
                    assert_matches!(called, Ok(Message { value, .. }) if value == [1]);
                } else {
                    assert_matches!(called, Err(Error::Refused { peer }) if peer == b.id());
                }
            }
        }
    }

    #[tokio::test]
    async fn a_message_past_a_limit_is_refused() {
        for (a, b) in pairs().await {
            let streams = (0..=WINDOW / SLOT).map(|_| futures::stream::empty().boxed());
            let many = Message {
                value: Vec::new(),
                streams: streams.collect(),
            };
            for message in [Message::from(vec![0; FRAME]), many] {
                let refused = soon(a.call(b.id(), message)).await;
                assert_matches!(refused, Err(Error::Limit { limit: FRAME }));
            }
        }
    }

    #[tokio::test]
    async fn a_streams_chunks_arrive_as_frames_up_to_its_first_error() {
        for (a, b) in pairs().await {
            let (read, chunks) = oneshot::channel();
            answering(&b, move |mut message| {
                let stream = message.streams.remove(0);
                let lengths = stream.map(|chunk| chunk.map(|chunk| chunk.len()));
                tokio::spawn(async move { drop(read.send(lengths.collect::<Vec<_>>().await)) });
                Some(Message::from(Vec::new()))
            });
            let ended = schema::Error::Reject("refused".into());
            let written = [
                Ok(Bytes::new()),
                Ok(Bytes::from(vec![7; FRAME + 1])),
                Ok(Bytes::new()),
                Err(ended.clone()),
                Ok(Bytes::from_static(b"after")),
            ];
            let message = Message {
                value: Vec::new(),
                streams: vec![futures::stream::iter(written).boxed()],
            };
            let called = soon(a.call(b.id(), message)).await;
            assert_matches!(called, Ok(_));
            let lengths = soon(chunks).await.expect("the stream is read");
            assert_eq!(lengths, [Ok(FRAME), Ok(1), Err(ended)]);
        }
    }

    #[tokio::test]
    async fn a_response_longer_than_a_frame_is_refused_for_good_and_none_ends_the_call_cut() {
        for (a, b) in pairs().await {
            answering(&b, |_| Some(Message::from(vec![0; FRAME])));
            let long = soon(a.call(b.id(), Message::from(vec![1]))).await;
            assert_matches!(long, Err(Error::Limit { limit: FRAME }));
            answering(&b, |_| None);
            let none = soon(a.call(b.id(), Message::from(vec![2]))).await;
            assert_matches!(none, Err(Error::Cut(_)));
        }
    }

    #[tokio::test]
    async fn an_endpoint_that_closed_reaches_no_peer_for_now() {
        for (a, b) in pairs().await {
            a.close().await;
            let called = soon(a.call(b.id(), Message::from(vec![1]))).await;
            assert_matches!(
                called,
                Err(error) if schema::Transient::is_transient(&error)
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
            let called = soon(a.call(b.id(), message)).await;
            assert_matches!(called, Ok(_));
            let dropped = soon(dropped).await;
            assert_matches!(dropped, Err(_));
        }
    }
}
