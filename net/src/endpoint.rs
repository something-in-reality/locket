//! [`Endpoint`], on iroh or in memory, and the [`Builder`] of one on iroh.

use std::fmt;
use std::sync::Arc;

use identity::{EndpointId, RelayUrl, SecretKey};

use crate::iroh::Iroh;
#[cfg(feature = "test-utils")]
use crate::iroh::Loopback;
#[cfg(feature = "test-utils")]
use crate::memory::Port;
use crate::{Handler, Message, Result, Stream};

/// An endpoint between kernels: on iroh, under a key, or on a [`Network`](crate::Network) in
/// memory. Clones share the endpoint.
///
/// On iroh, a message is one bidirectional QUIC stream, and each stream it carries a
/// unidirectional QUIC stream of its own; a stream of another protocol is a bidirectional QUIC
/// stream on that protocol's ALPN. A connection to a peer waits no longer than 30 seconds. The
/// endpoint homes on the fastest of its relays, iroh's and the locket's, and resolves a peer's id
/// to each of them; no address is published.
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

impl Endpoint {
    /// Returns the builder of an endpoint on iroh under `key`.
    pub fn builder(key: SecretKey) -> Builder {
        Builder {
            key,
            relay: None,
            port: None,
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

    /// Sends `message` to `peer`, and returns its answer.
    ///
    /// # Errors
    ///
    /// - [`Error::Connect`](crate::Error::Connect), [`Error::TimedOut`](crate::Error::TimedOut)
    ///   and [`Error::Unreachable`](crate::Error::Unreachable) where the peer is not reached.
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

    /// Opens a stream of the protocol `alpn` to `peer`.
    ///
    /// # Errors
    ///
    /// As [`Endpoint::call`], where the peer is not reached or the connection is cut.
    pub async fn open(&self, peer: EndpointId, alpn: &[u8]) -> Result<Stream> {
        match &self.0 {
            Kind::Iroh(iroh) => iroh.open(peer, alpn).await,
            #[cfg(feature = "test-utils")]
            Kind::Memory(port) => port.open(peer, alpn).await,
        }
    }

    /// Hands `handler` each message from any peer, and each stream of its protocols from a peer
    /// it answers is a member, in place of the handler it was handed before.
    pub fn serve(&self, handler: impl Handler) {
        let handler: Arc<dyn Handler> = Arc::new(handler);
        match &self.0 {
            Kind::Iroh(iroh) => iroh.serve(handler),
            #[cfg(feature = "test-utils")]
            Kind::Memory(port) => port.serve(handler),
        }
    }
}

/// The builder of an [`Endpoint`] on iroh.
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
    /// Homes the endpoint on `relay` beside iroh's relays, where it is one.
    pub fn relay(self, relay: Option<RelayUrl>) -> Builder {
        Builder { relay, ..self }
    }

    /// Binds UDP port `port` on IPv4, where it is one, as a host's endpoint binds the port its
    /// firewall opens; any port the system picks where it is `None`.
    pub fn port(self, port: Option<u16>) -> Builder {
        Builder { port, ..self }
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
