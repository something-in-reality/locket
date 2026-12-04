//! TCP through the gateway: a connection's PROXY protocol version 2 header, its delivery to a
//! port of the loopback, and [`Forwarder`], which delivers what the edge sends on [`TCP`].

use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, OnceLock};

use client::control::Topology;
use client::identity::Report;
use client::{AcceptError, Connection, ProtocolHandler};
use iroh::endpoint::VarInt;
use proxy_header::io::ProxiedStream;
use proxy_header::{ParseConfig, ProxiedAddress, ProxyHeader, Tlv};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tracing::debug;

use crate::tls::HANDSHAKE;
use crate::{Config, TCP};

/// The application error code of a connection a forwarder closes: its peer is not the edge.
const NOT_EDGE: VarInt = VarInt::from_u32(1);

/// Returns the PROXY protocol version 2 header of a connection from `client` to `edge`, the
/// edge's address and port, naming `name` as its authority (`PP2_TYPE_AUTHORITY`).
pub(crate) fn header(client: SocketAddr, edge: SocketAddr, name: &str) -> Vec<u8> {
    let address = ProxiedAddress::stream(client, edge);
    let header = ProxyHeader::with_tlvs(Some(address), [Tlv::Authority(name.into())]);
    let mut encoded = Vec::new();
    header
        .encode_v2(&mut encoded)
        .expect("a client's and an edge's address of one connection are of one family");
    encoded
}

/// Connects to `port` on 127.0.0.1 and sends `header` first.
///
/// # Errors
///
/// An I/O error for a connection refused or failing.
pub(crate) async fn deliver(port: u16, header: &[u8]) -> io::Result<TcpStream> {
    let mut tcp = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
    tcp.write_all(header).await?;
    Ok(tcp)
}

/// Copies between `client` and `service` in both directions until both end.
pub(crate) async fn splice<C, S>(mut client: C, mut service: S)
where
    C: AsyncRead + AsyncWrite + Unpin,
    S: AsyncRead + AsyncWrite + Unpin,
{
    if let Err(error) = tokio::io::copy_bidirectional(&mut client, &mut service).await {
        debug!(error = %Report::new(&error), "TCP connection ended");
    }
}

/// The [`ProtocolHandler`] of [`TCP`]: each bidirectional stream from the edge's unit opens with
/// the PROXY header of a client's connection, whose destination port and authority name a TCP
/// ingress of this host, and is then that connection, delivered behind the header where the
/// ingress takes one.
#[derive(Debug, Clone)]
pub(crate) struct Forwarder {
    config: Arc<Config>,
    topology: Arc<OnceLock<watch::Receiver<Topology>>>,
}

impl Forwarder {
    /// Returns the forwarder of `config`'s TCP ingress, admitting the edge by `topology` once
    /// the client that serves it sets it.
    pub(crate) fn new(
        config: Arc<Config>,
        topology: Arc<OnceLock<watch::Receiver<Topology>>>,
    ) -> Forwarder {
        Forwarder { config, topology }
    }

    /// Delivers the connection of `stream`, which opens with its PROXY header, to the ingress
    /// the header names.
    async fn forward<S>(&self, stream: S) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let config = ParseConfig {
            allow_v1: false,
            ..ParseConfig::default()
        };
        let proxied = ProxiedStream::create_from_tokio(stream, config);
        let proxied = tokio::time::timeout(HANDSHAKE, proxied).await;
        let proxied = proxied.map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
        let header = proxied.proxy_header();
        let port = header
            .proxied_address()
            .map(|address| address.destination.port());
        let name = header.authority();
        let ingress = self.config.tcp.iter();
        let ingress = ingress
            .filter(|tcp| tcp.forwarder.is_none())
            .find(|tcp| Some(tcp.port) == port && Some(tcp.name.as_str()) == name)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no TCP ingress of header"))?;
        let mut encoded = Vec::new();
        if ingress.proxy_protocol {
            header
                .encode_v2(&mut encoded)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        }
        let service = deliver(ingress.local, &encoded).await?;
        splice(proxied, service).await;
        Ok(())
    }
}

impl ProtocolHandler for Forwarder {
    /// Serves each bidirectional stream of `connection` as one connection to a TCP ingress, if
    /// its peer is the edge's unit, until the connection closes; closes it otherwise.
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let peer = connection.remote_id();
        let edge = self.topology.get();
        let edge = edge.zip(self.config.edge.as_ref());
        let edge = edge.and_then(|(topology, edge)| edge.resolve(&topology.borrow()));
        if edge != Some(peer) {
            debug!(%peer, "refused {TCP}: not the edge");
            connection.close(NOT_EDGE, b"not the edge");
            return Ok(());
        }
        // A failed `accept_bi` is the connection's end, which closes every stream.
        while let Ok((send, receive)) = connection.accept_bi().await {
            let forwarder = self.clone();
            tokio::spawn(async move {
                let stream = tokio::io::join(receive, send);
                if let Err(error) = forwarder.forward(stream).await {
                    debug!(%peer, error = %Report::new(&error), "stream of {TCP} refused");
                }
            });
        }
        Ok(())
    }
}
