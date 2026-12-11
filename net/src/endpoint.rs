//! [`Endpoint`], on iroh or in memory, the [`Builder`] of one on iroh, the [`Members`] it
//! accepts connections from, and what arrives at one ([`Incoming`]).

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

/// An endpoint between kernels: on iroh, under a key, or on a [`Network`](crate::Network) in
/// memory. Clones share the endpoint.
///
/// On iroh, a message is one bidirectional QUIC stream, and each stream it carries a
/// unidirectional QUIC stream of its own; a stream of another protocol is a bidirectional QUIC
/// stream on that protocol's ALPN. A connection to a peer waits no longer than 30 seconds. The
/// endpoint homes on the fastest of its relays, iroh's and the locket's, and resolves a peer's id
/// to each of them; no address is published.
///
/// It accepts a connection only from a member ([`Endpoint::admit`]): from none until it is told
/// its members.
#[derive(Clone)]
pub struct Endpoint(Kind);

/// What an endpoint is on.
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

/// What arrives at an endpoint, from the peer it names.
pub enum Incoming {
    /// A message, whose answer is sent on `answer`. Dropping `answer` ends the peer's call with
    /// an error.
    Message {
        /// The peer it is from.
        peer: EndpointId,
        /// The message.
        message: Message,
        /// Takes the answer.
        answer: oneshot::Sender<Message>,
    },
    /// A stream of the protocol `alpn`, which the peer opened.
    BiStream {
        /// The peer it is from.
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

/// The members an endpoint accepts connections from: none until they are set. Clones share
/// them.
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

/// What an endpoint hands over as it arrives, in order, one at a time: what arrives while one
/// waits to be taken waits with it. Clones share the queue.
#[derive(Debug, Clone)]
pub(crate) struct Inbox(Arc<Mutex<mpsc::Receiver<Incoming>>>);

impl Inbox {
    /// Returns the inbox, and what hands it what arrives.
    pub(crate) fn new() -> (mpsc::Sender<Incoming>, Inbox) {
        let (sender, receiver) = mpsc::channel(1);
        (sender, Inbox(Arc::new(Mutex::new(receiver))))
    }

    /// Returns what arrives next; `None` once the endpoint is closed and what arrived is taken.
    pub(crate) async fn next(&self) -> Option<Incoming> {
        self.0.lock().await.recv().await
    }
}

impl Endpoint {
    /// Returns the builder of an endpoint on iroh under `key`.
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

    /// Returns the endpoint on `port` of a network in memory.
    #[cfg(feature = "test-utils")]
    pub(crate) fn memory(port: Port) -> Endpoint {
        Endpoint(Kind::Memory(port))
    }

    /// Closes the endpoint, as a machine powered off: it leaves the network, and what is in
    /// flight to it or from it ends with an error. A clone is closed with it.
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

    /// Accepts connections from the peers `members` contains alone, in place of the members it
    /// accepted before. A connection of a peer that is no longer a member is closed at its next
    /// message or stream.
    pub fn admit(&self, members: impl Members) {
        match &self.0 {
            Kind::Iroh(iroh) => iroh.admit(members),
            #[cfg(feature = "test-utils")]
            Kind::Memory(port) => port.admit(members),
        }
    }

    /// Returns the IP addresses the endpoint holds: on iroh, its interfaces', and those its relays
    /// observe it at, public where it is reached from the internet; in memory, those it joined the
    /// network with.
    #[must_use]
    pub fn addresses(&self) -> BTreeSet<IpAddr> {
        match &self.0 {
            Kind::Iroh(iroh) => iroh.addresses(),
            #[cfg(feature = "test-utils")]
            Kind::Memory(port) => port.addresses().clone(),
        }
    }

    /// Returns [`Endpoint::addresses`] as they change: those the endpoint holds, then each change.
    /// It ends once the last clone of the endpoint is dropped.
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

    /// Sends `message` to `peer`, and returns its answer.
    ///
    /// # Errors
    ///
    /// - [`Error::Connect`](crate::Error::Connect), [`Error::TimedOut`](crate::Error::TimedOut)
    ///   and [`Error::Unreachable`](crate::Error::Unreachable) where the peer is not reached.
    /// - [`Error::Refused`](crate::Error::Refused) where the peer holds this endpoint no member.
    /// - [`Error::Cut`](crate::Error::Cut) where the connection is cut before the answer.
    /// - [`Error::Limit`](crate::Error::Limit) and [`Error::Decode`](crate::Error::Decode) where
    ///   the message or its answer is past its limit or no frame.
    pub async fn call(&self, peer: EndpointId, message: Message) -> Result<Message> {
        match &self.0 {
            Kind::Iroh(iroh) => iroh.call(peer, message).await,
            #[cfg(feature = "test-utils")]
            Kind::Memory(port) => port.call(peer, message).await,
        }
    }

    /// Opens a stream of the protocol `alpn` to `peer`. A peer that does not accept the
    /// protocol ends the stream unanswered.
    ///
    /// # Errors
    ///
    /// As [`Endpoint::call`], where the peer is not reached or the connection is cut.
    pub async fn open(&self, peer: EndpointId, alpn: &'static [u8]) -> Result<BiStream> {
        match &self.0 {
            Kind::Iroh(iroh) => iroh.open(peer, alpn).await,
            #[cfg(feature = "test-utils")]
            Kind::Memory(port) => port.open(peer, alpn).await,
        }
    }

    /// Returns what arrives next from a member: a message, or a stream of a protocol the endpoint
    /// accepts. Returns `None` once the endpoint is closed. Concurrent callers each take a
    /// different arrival; while none takes one, what arrives waits.
    pub async fn accept(&self) -> Option<Incoming> {
        match &self.0 {
            Kind::Iroh(iroh) => iroh.accept().await,
            #[cfg(feature = "test-utils")]
            Kind::Memory(port) => port.accept().await,
        }
    }
}

/// The builder of an [`Endpoint`] on iroh.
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
    /// Homes the endpoint on `relay` beside iroh's relays, where it is one.
    pub fn relay(self, relay: Option<RelayUrl>) -> Builder {
        Builder { relay, ..self }
    }

    /// Binds UDP port `port` on IPv4, where it is one, as a host's endpoint binds the port its
    /// firewall opens; any port the system picks where it is `None`.
    pub fn port(self, port: Option<u16>) -> Builder {
        Builder { port, ..self }
    }

    /// Accepts the streams of the protocols `alpns` beside messages; none where unset.
    pub fn alpns(self, alpns: &'static [&'static [u8]]) -> Builder {
        Builder { alpns, ..self }
    }

    /// Binds on loopback alone, finding and found by the other endpoints of `loopback`, with no
    /// relay.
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
    /// [`Error::Bind`](crate::Error::Bind) where it cannot bind, as while another socket holds
    /// its port.
    pub async fn bind(self) -> Result<Endpoint> {
        let iroh = Iroh::bind(self).await?;
        Ok(Endpoint(Kind::Iroh(Arc::new(iroh))))
    }
}
