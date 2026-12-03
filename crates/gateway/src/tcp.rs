//! TCP through the gateway: each connection to a service's port, prefixed with a PROXY protocol
//! version 2 header, delivered to the service on its host's loopback address, over [`TCP_ALPN`]
//! when that host is another.

use std::fmt;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

use identity::{EndpointId, Report};
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use protocol::process::Listener;
use proxy_header::io::ProxiedStream;
use proxy_header::{ParseConfig, ProxiedAddress, ProxyHeader, Tlv};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tracing::debug;

use crate::tls::HANDSHAKE;
use crate::{TCP_ALPN, Trusted};

/// Returns the PROXY protocol version 2 header of a connection from `client` to `gateway`, the
/// gateway's address and port, naming `name` as its authority (`PP2_TYPE_AUTHORITY`).
pub(crate) fn header(client: SocketAddr, gateway: SocketAddr, name: &str) -> Vec<u8> {
    let address = ProxiedAddress::stream(client, gateway);
    let header = ProxyHeader::with_tlvs(Some(address), [Tlv::Authority(name.into())]);
    let mut encoded = Vec::new();
    header
        .encode_v2(&mut encoded)
        .expect("a client's and a gateway's address of one connection are of one family");
    encoded
}

/// Connects to `listener` on the loopback address and sends `header` first.
///
/// # Errors
///
/// An I/O error for a connection refused or failing.
pub(crate) async fn deliver(listener: &Listener, header: &[u8]) -> io::Result<TcpStream> {
    let mut tcp = TcpStream::connect((Ipv4Addr::LOCALHOST, listener.local)).await?;
    tcp.write_all(header).await?;
    Ok(tcp)
}

/// Copies between `client` and `service` in both directions until both end.
pub(crate) async fn splice<C, S>(mut client: C, mut service: S, name: &str)
where
    C: AsyncRead + AsyncWrite + Unpin,
    S: AsyncRead + AsyncWrite + Unpin,
{
    if let Err(error) = tokio::io::copy_bidirectional(&mut client, &mut service).await {
        debug!(%name, error = %Report::new(&error), "TCP connection ended");
    }
}

/// A host's listeners, as the gateway reaches them over [`TCP_ALPN`]: each bidirectional stream
/// opens with the PROXY header of the client's connection, whose destination port and authority
/// name a listener of the host, and is then that connection.
#[derive(Clone)]
pub struct Listeners {
    listeners: Arc<[Listener]>,
    trusted: Trusted,
}

impl fmt::Debug for Listeners {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Listeners")
            .field("listeners", &self.listeners)
            .finish_non_exhaustive()
    }
}

impl Listeners {
    /// Returns the host's `listeners`, reached by the endpoints `trusted` accepts.
    pub fn new(
        listeners: Vec<Listener>,
        trusted: impl Fn(&EndpointId) -> bool + Send + Sync + 'static,
    ) -> Listeners {
        Listeners {
            listeners: listeners.into(),
            trusted: Arc::new(trusted),
        }
    }

    /// Delivers the connection of `stream`, which opens with its PROXY header, to the listener
    /// the header names.
    async fn serve<S>(&self, stream: S) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let config = ParseConfig {
            allow_v1: false,
            ..ParseConfig::default()
        };
        let proxied =
            tokio::time::timeout(HANDSHAKE, ProxiedStream::create_from_tokio(stream, config))
                .await
                .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
        let header = proxied.proxy_header();
        let port = header
            .proxied_address()
            .map(|address| address.destination.port());
        let name = header.authority();
        let listener = self
            .listeners
            .iter()
            .find(|listener| Some(listener.port) == port && Some(listener.name.as_str()) == name)
            .ok_or_else(|| {
                let refused = format!("no listener at `{}` port {port:?}", name.unwrap_or(""));
                io::Error::new(io::ErrorKind::NotFound, refused)
            })?;
        let mut encoded = Vec::new();
        header
            .encode_v2(&mut encoded)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let service = deliver(listener, &encoded).await?;
        splice(proxied, service, &listener.name).await;
        Ok(())
    }
}

impl ProtocolHandler for Listeners {
    /// Serves each bidirectional stream of `connection`, from an endpoint `trusted` accepts, as
    /// one connection to a listener, until the connection closes.
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let remote = connection.remote_id();
        if !(self.trusted)(&remote) {
            debug!(%remote, "refused {TCP_ALPN:?}: no host of the locket");
            return Ok(());
        }
        // A failed `accept_bi` is the connection's end, which closes every stream.
        while let Ok((send, receive)) = connection.accept_bi().await {
            let listeners = self.clone();
            tokio::spawn(async move {
                let stream = tokio::io::join(receive, send);
                if let Err(error) = listeners.serve(stream).await {
                    debug!(%remote, error = %Report::new(&error), "stream of {TCP_ALPN:?} refused");
                }
            });
        }
        Ok(())
    }
}
