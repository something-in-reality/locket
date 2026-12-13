//! [`Network`]: what a kernel's `wasi:sockets` reaches. It resolves names, connects to an
//! address and listens on one, and a connection is a stream of bytes in each direction. The
//! kernel decides nothing about addresses: a component with the `sockets` grant reaches whatever
//! the network reaches, and one without reaches nothing ([`crate::sockets`]).
//!
//! [`SystemNetwork`] is the host's: the system's resolver and TCP, through tokio. A simulation
//! gives the kernel a network of its own ([`Builder::network`](crate::Builder::network)).

use std::fmt;
use std::io;
use std::net::{IpAddr, SocketAddr};

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{StreamExt as _, TryFutureExt as _};
use tokio::io::{AsyncRead, AsyncWrite};

/// A connection's bytes, in both directions.
pub trait Io: AsyncRead + AsyncWrite + Send + Unpin + 'static {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin + 'static> Io for T {}

/// A connection, accepted or connected.
pub struct Connection {
    /// The bytes received and sent. Shutting down its writing side ends what the peer reads.
    pub io: Box<dyn Io>,
    /// The address of this end.
    pub local: SocketAddr,
    /// The address of the peer.
    pub peer: SocketAddr,
}

impl fmt::Debug for Connection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Connection")
            .field("local", &self.local)
            .field("peer", &self.peer)
            .finish_non_exhaustive()
    }
}

/// A socket listening on one address: the address, and the connections it accepts.
pub struct Listener {
    /// The address it listens on, with the port the network chose if it was asked for port 0.
    pub local: SocketAddr,
    /// Each connection it accepts, or the error of a failed accept, which does not end it.
    pub accepted: BoxStream<'static, io::Result<Connection>>,
}

impl fmt::Debug for Listener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Listener")
            .field("local", &self.local)
            .finish_non_exhaustive()
    }
}

/// The network a kernel's `wasi:sockets` reaches.
pub trait Network: Send + Sync + 'static {
    /// Returns the addresses the DNS name `name` resolves to.
    ///
    /// # Errors
    ///
    /// Returns the resolver's error, of kind [`io::ErrorKind::NotFound`] for a name with no
    /// address.
    fn resolve(&self, name: &str) -> BoxFuture<'static, io::Result<Vec<IpAddr>>>;

    /// Connects to `address`.
    ///
    /// # Errors
    ///
    /// Returns the connection's error, such as [`io::ErrorKind::ConnectionRefused`].
    fn connect(&self, address: SocketAddr) -> BoxFuture<'static, io::Result<Connection>>;

    /// Listens on `address`. An unspecified address listens on every address of the host, and
    /// `[::]` on both families.
    ///
    /// # Errors
    ///
    /// Returns the error of binding the address, such as [`io::ErrorKind::AddrInUse`].
    fn listen(&self, address: SocketAddr) -> io::Result<Listener>;
}

/// The host's network: the system's resolver, and TCP.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemNetwork;

impl Network for SystemNetwork {
    fn resolve(&self, name: &str) -> BoxFuture<'static, io::Result<Vec<IpAddr>>> {
        let name = name.to_owned();
        Box::pin(async move {
            let resolved = tokio::net::lookup_host((name.as_str(), 0)).await?;
            Ok(resolved
                .map(|address| address.ip().to_canonical())
                .collect())
        })
    }

    fn connect(&self, address: SocketAddr) -> BoxFuture<'static, io::Result<Connection>> {
        Box::pin(
            tokio::net::TcpStream::connect(address).and_then(|stream| async move {
                Ok(Connection {
                    local: stream.local_addr()?,
                    peer: stream.peer_addr()?,
                    io: Box::new(stream),
                })
            }),
        )
    }

    fn listen(&self, address: SocketAddr) -> io::Result<Listener> {
        let listener = std::net::TcpListener::bind(address)?;
        listener.set_nonblocking(true)?;
        let listener = tokio::net::TcpListener::from_std(listener)?;
        let local = listener.local_addr()?;
        let accepted = futures::stream::unfold(listener, |listener| async move {
            let accepted = listener.accept().await.and_then(|(stream, peer)| {
                Ok(Connection {
                    local: stream.local_addr()?,
                    peer,
                    io: Box::new(stream),
                })
            });
            Some((accepted, listener))
        });
        Ok(Listener {
            local,
            accepted: accepted.boxed(),
        })
    }
}
