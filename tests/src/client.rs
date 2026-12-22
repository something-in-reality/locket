//! A client on the internet, and the software of a host: connections on the simulation's network
//! ([`Tcp`]), and a held port ([`Held`]).

use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;

use bytes::Bytes;
use http_body_util::Full;
use rustls::client::danger::ServerCertVerifier;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, ServerName};
use simulation::acme::{Any, client};
use simulation::client::{Trusted, exchange};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio_rustls::TlsConnector;

/// Returns the first certificate of the PEM `chain`.
///
/// # Panics
///
/// Panics if `chain` does not begin with a PEM certificate.
pub fn leaf(chain: &str) -> CertificateDer<'static> {
    let first = CertificateDer::pem_slice_iter(chain.as_bytes()).next();
    first
        .expect("a chain holds a certificate")
        .expect("a chain is PEM")
}

/// Returns the ClientHello a client sends for `name`.
///
/// # Panics
///
/// Panics if `name` is not a DNS name.
pub fn client_hello(name: &str) -> Vec<u8> {
    let config = Arc::new(client(Arc::new(Any::default()), b"http/1.1"));
    let name = ServerName::try_from(name.to_owned()).expect("a DNS name");
    let mut connection = rustls::ClientConnection::new(config, name).expect("a connection");
    let mut hello = Vec::new();
    connection
        .write_tls(&mut hello)
        .expect("the ClientHello is written");
    hello
}

/// A port of a host's loopback address that a test holds ([`crate::Sim::hold`]), until it is
/// dropped.
pub struct Held {
    pub(crate) _listener: kernel::Listener,
}

impl fmt::Debug for Held {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Held").finish_non_exhaustive()
    }
}

/// A connection on the simulation's network, either from a client to the edge ([`crate::Sim::tcp`])
/// or from the edge to a module's service ([`crate::Sim::backend`]). It runs over TLS once
/// [`Tcp::tls`] opens it.
pub struct Tcp {
    stream: Box<dyn Stream>,
    local: SocketAddr,
    peer: SocketAddr,
    /// The first certificate the peer presented, if TLS was opened.
    presented: Option<CertificateDer<'static>>,
    trusted: Arc<Trusted>,
}

/// The byte stream of a [`Tcp`]: plain TCP, or TLS over TCP.
trait Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static {}

impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> Stream for T {}

impl fmt::Debug for Tcp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tcp")
            .field("local", &self.local)
            .field("peer", &self.peer)
            .field("tls", &self.presented.is_some())
            .finish_non_exhaustive()
    }
}

impl Tcp {
    /// Returns `connection`, whose TLS trusts the certificates `trusted` verifies.
    pub(crate) fn new(connection: kernel::Connection, trusted: Arc<Trusted>) -> Tcp {
        Tcp {
            stream: Box::new(tokio::io::join(connection.received, connection.sent)),
            local: connection.local,
            peer: connection.peer,
            presented: None,
            trusted,
        }
    }

    /// Returns the address of this end of the connection.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    /// Returns the address of the other end of the connection.
    #[must_use]
    pub fn peer_addr(&self) -> SocketAddr {
        self.peer
    }

    /// Opens TLS over the connection as a client for `name`, offering HTTP/1.1 and trusting the
    /// ACME directory's CA, and returns the TLS connection.
    ///
    /// # Errors
    ///
    /// Returns the handshake's error if the peer does not present a certificate issued by the CA
    /// for `name`.
    ///
    /// # Panics
    ///
    /// Panics if `name` is not a DNS name.
    pub async fn tls(self, name: &str) -> io::Result<Tcp> {
        let verifier: Arc<dyn ServerCertVerifier> = Arc::clone(&self.trusted) as _;
        let connector = TlsConnector::from(Arc::new(client(verifier, b"http/1.1")));
        let server = ServerName::try_from(name.to_owned()).expect("a DNS name");
        let tls = connector.connect(server, self.stream).await?;
        let presented = tls.get_ref().1.peer_certificates().and_then(<[_]>::first);
        Ok(Tcp {
            presented: presented.map(|certificate| certificate.clone().into_owned()),
            stream: Box::new(tls),
            ..self
        })
    }

    /// Returns the first certificate the peer presented, if TLS is open.
    #[must_use]
    pub fn presented(&self) -> Option<&CertificateDer<'static>> {
        self.presented.as_ref()
    }

    /// Writes `bytes` to the connection.
    ///
    /// # Panics
    ///
    /// Panics if the connection fails.
    pub async fn write(&mut self, bytes: &[u8]) {
        self.stream
            .write_all(bytes)
            .await
            .expect("the bytes are written");
        self.stream.flush().await.expect("the bytes are flushed");
    }

    /// Reads the next `length` bytes of the connection.
    ///
    /// # Panics
    ///
    /// Panics if the connection fails or ends first.
    pub async fn read(&mut self, length: usize) -> Vec<u8> {
        let mut read = vec![0; length];
        let filled = self.stream.read_exact(&mut read).await;
        filled.expect("the bytes are read");
        read
    }

    /// Sends `request` over the connection as HTTP/1.1, and returns the response.
    ///
    /// # Panics
    ///
    /// Panics if the peer does not respond.
    pub async fn request(self, request: http::Request<Bytes>) -> http::Response<Bytes> {
        let answer = exchange(self.stream, request.map(Full::new)).await;
        answer.expect("an answer")
    }
}
