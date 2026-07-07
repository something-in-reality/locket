//! Loopback services carried over iroh. `serve` accepts each ALPN and pipes
//! every stream to a local socket — sshd on every host, a cluster service
//! (log, cache, database) where it runs. `run`/`carry` are the client side of any such
//! service: loopback in, mesh out.

use std::net::SocketAddr;

use anyhow::{Context, Result};
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use tokio::net::{TcpListener, TcpStream};

use crate::network::{Endpoint, EndpointAddr};

pub const LOG_ALPN: &[u8] = b"012/log/0";
pub const CACHE_ALPN: &[u8] = b"012/cache/0";
pub const DATABASE_ALPN: &[u8] = b"012/database/0";
/// Every host serves its own deliver door — pushed secrets land here.
pub const DELIVER_ALPN: &[u8] = b"012/deliver/0";
pub const DELIVER_ADDR: SocketAddr =
    SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 8014);

/// Accept each `(alpn, addr)`, piping every stream on that ALPN to the loopback
/// socket. One router per endpoint — iroh accepts a single ALPN set — so a host
/// registers all its mesh-served loopback sockets here at once.
pub fn serve(
    endpoint: Endpoint,
    forwards: impl IntoIterator<Item = (&'static [u8], SocketAddr)>,
) -> Router {
    let mut builder = Router::builder(endpoint);
    for (alpn, addr) in forwards {
        builder = builder.accept(alpn, Forward { addr });
    }
    builder.spawn()
}

#[derive(Debug, Clone)]
struct Forward {
    addr: SocketAddr,
}

impl ProtocolHandler for Forward {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        // One bidi stream is one client connection; the loop ends when the
        // peer's connection does.
        while let Ok((send, recv)) = connection.accept_bi().await {
            let addr = self.addr;
            tokio::spawn(async move {
                if let Err(e) = pipe(send, recv, addr).await {
                    tracing::warn!(error = %e, %addr, "forward failed");
                }
            });
        }
        Ok(())
    }
}

async fn pipe(
    send: iroh::endpoint::SendStream,
    recv: iroh::endpoint::RecvStream,
    addr: SocketAddr,
) -> Result<()> {
    let mut tcp = TcpStream::connect(addr)
        .await
        .with_context(|| format!("dialing {addr}"))?;
    let mut stream = tokio::io::join(recv, send);
    tokio::io::copy_bidirectional(&mut tcp, &mut stream).await?;
    Ok(())
}

/// Carry each connection accepted on `listener` to the host serving `alpn`
/// over one iroh bidi stream. Runs forever; per-connection failures are not
/// fatal — the service may be ahead of or behind this host.
pub async fn run(endpoint: Endpoint, listener: TcpListener, to: EndpointAddr, alpn: &'static [u8]) {
    loop {
        if let Ok((tcp, _)) = listener.accept().await {
            let endpoint = endpoint.clone();
            let to = to.clone();
            tokio::spawn(async move {
                if let Err(e) = carry(endpoint, tcp, to, alpn).await {
                    tracing::warn!(error = %e, "carry failed");
                }
            });
        }
    }
}

async fn carry(
    endpoint: Endpoint,
    mut tcp: TcpStream,
    to: EndpointAddr,
    alpn: &'static [u8],
) -> Result<()> {
    let connection = endpoint
        .connect(to, alpn)
        .await
        .context("dialing the serving host")?;
    let (send, recv) = connection.open_bi().await.context("opening a stream")?;
    let mut stream = tokio::io::join(recv, send);
    tokio::io::copy_bidirectional(&mut tcp, &mut stream).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // The full path a log client's bytes take: loopback TCP → iroh bidi
    // stream → loopback TCP, with an echo standing in for the broker.
    #[tokio::test]
    async fn bytes_round_trip_through_the_tunnel() -> Result<()> {
        let echo = TcpListener::bind("127.0.0.1:0").await?;
        let broker = echo.local_addr()?;
        tokio::spawn(async move {
            while let Ok((mut tcp, _)) = echo.accept().await {
                tokio::spawn(async move {
                    let (mut rd, mut wr) = tcp.split();
                    tokio::io::copy(&mut rd, &mut wr).await.ok();
                });
            }
        });

        let server = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
            .relay_mode(iroh::RelayMode::Disabled)
            .bind()
            .await?;
        let router = serve(server.clone(), [(LOG_ALPN, broker)]);
        let to = server.addr();

        let client = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
            .relay_mode(iroh::RelayMode::Disabled)
            .bind()
            .await?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let local = listener.local_addr()?;
        tokio::spawn(run(client, listener, to, LOG_ALPN));

        let mut tcp = TcpStream::connect(local).await?;
        tcp.write_all(b"over the log").await?;
        let mut buf = [0u8; 12];
        tcp.read_exact(&mut buf).await?;
        assert_eq!(&buf, b"over the log");

        router.shutdown().await?;
        Ok(())
    }
}
