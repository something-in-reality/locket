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
use crate::{BiStream, Message, Result};

/// An endpoint for communication between kernels: either on iroh with a secret key, or on a
/// [`Network`](crate::Network) in memory. Clones share the endpoint.
///
/// On iroh, a message is one bidirectional QUIC stream, and each stream the message carries is a
/// separate unidirectional QUIC stream. A stream of another protocol is a bidirectional QUIC
/// stream on that protocol's ALPN. Connecting to a peer times out after 30 seconds. The endpoint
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

/// A message or stream that arrived at an endpoint, with the peer that sent it.
pub enum Incoming {
    /// A message, whose response is sent on `answer`. Dropping `answer` ends the peer's call
    /// with an error.
    Message {
        /// The peer that sent the message.
        peer: EndpointId,
        /// The message.
        message: Message,
        /// Receives the response.
        answer: oneshot::Sender<Message>,
    },
    /// A stream of the protocol `alpn`, which the peer opened.
    BiStream {
        /// The peer that opened the stream.
        peer: EndpointId,
        /// The protocol's ALPN.
        alpn: &'static [u8],
        /// The stream.
        stream: BiStream,
    },
}

impl fmt::Debug for Incoming {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Incoming::Message { peer, message, .. } => f
                .debug_struct("Message")
                .field("peer", peer)
                .field("message", message)
                .finish_non_exhaustive(),
            Incoming::BiStream { peer, alpn, .. } => f
                .debug_struct("BiStream")
                .field("peer", peer)
                .field("alpn", &String::from_utf8_lossy(alpn))
                .finish_non_exhaustive(),
        }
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
            alpns: &[],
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
    /// message or stream in flight to or from it ends with an error. Its clones are closed too.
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
    /// connection from a peer that is no longer a member is closed at its next message or stream.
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
                let held = futures::stream::once(std::future::ready(port.addresses().clone()));
                held.chain(futures::stream::pending()).boxed()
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

    /// Opens a stream of the protocol `alpn` to `peer`. If the peer does not accept the
    /// protocol, it ends the stream without a response.
    ///
    /// # Errors
    ///
    /// The same errors as [`Endpoint::call`] if the peer is not reached or the connection is cut.
    pub async fn open(&self, peer: EndpointId, alpn: &'static [u8]) -> Result<BiStream> {
        match &self.0 {
            Kind::Iroh(iroh) => iroh.open(peer, alpn).await,
            #[cfg(feature = "test-utils")]
            Kind::Memory(port) => port.open(peer, alpn).await,
        }
    }

    /// Returns the next message, or stream of a protocol the endpoint accepts, that arrives from a
    /// member. Returns `None` once the endpoint is closed. Concurrent callers each receive a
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
    pub(crate) alpns: &'static [&'static [u8]],
    #[cfg(feature = "test-utils")]
    pub(crate) loopback: Option<Loopback>,
}

impl fmt::Debug for Builder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Builder")
            .field("id", &self.key.public())
            .field("relay", &self.relay)
            .field("port", &self.port)
            .field("alpns", &self.alpns.len())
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

    /// Accepts streams of the protocols `alpns` in addition to messages. If unset, no other
    /// protocol is accepted.
    pub fn alpns(self, alpns: &'static [&'static [u8]]) -> Builder {
        Builder { alpns, ..self }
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
