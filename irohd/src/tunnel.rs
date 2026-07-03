//! The log tunnel: one loopback socket per host, carried over iroh. The log
//! host's irohd accepts the ALPN and forwards streams to local iggy; every
//! other irohd listens on loopback and pipes each connection to the log host.

use std::net::SocketAddr;

use anyhow::{Context, Result};
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use tokio::net::{TcpListener, TcpStream};
use tracing::{Instrument, info, info_span, warn};

use crate::network::{Endpoint, EndpointAddr};

pub const ALPN: &[u8] = b"012/log/0";

/// Accept the log ALPN, forwarding each stream to the local broker at `addr`.
pub fn serve(endpoint: Endpoint, addr: SocketAddr) -> Router {
    Router::builder(endpoint)
        .accept(ALPN, Forward { addr })
        .spawn()
}

#[derive(Debug, Clone)]
struct Forward {
    addr: SocketAddr,
}

impl ProtocolHandler for Forward {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let span = info_span!(
            "tunnel",
            peer = %connection.remote_id().fmt_short(),
            alpn = %String::from_utf8_lossy(connection.alpn()),
        );
        async move {
            info!("tunnel up");
            // One bidi stream is one broker connection; the loop ends when the
            // peer's connection does.
            while let Ok((send, recv)) = connection.accept_bi().await {
                let addr = self.addr;
                tokio::spawn(
                    async move {
                        if let Err(e) = pipe(send, recv, addr).await {
                            warn!(error = %e, "log forward failed");
                        }
                    }
                    .in_current_span(),
                );
            }
            Ok(())
        }
        .instrument(span)
        .await
    }
}

async fn pipe(
    send: iroh::endpoint::SendStream,
    recv: iroh::endpoint::RecvStream,
    addr: SocketAddr,
) -> Result<()> {
    let mut tcp = TcpStream::connect(addr)
        .await
        .with_context(|| format!("dialing the broker at {addr}"))?;
    let mut stream = tokio::io::join(recv, send);
    tokio::io::copy_bidirectional(&mut tcp, &mut stream).await?;
    Ok(())
}

/// Carry each connection accepted on `listener` to the log host over one
/// iroh bidi stream. Runs forever; per-connection failures are logged, not
/// fatal — the broker may be ahead of or behind this host.
pub async fn run(endpoint: Endpoint, listener: TcpListener, to: EndpointAddr) {
    loop {
        match listener.accept().await {
            Ok((tcp, _)) => {
                let endpoint = endpoint.clone();
                let to = to.clone();
                tokio::spawn(async move {
                    if let Err(e) = carry(endpoint, tcp, to).await {
                        warn!(error = %e, "log tunnel failed");
                    }
                });
            }
            Err(e) => warn!(error = %e, "log tunnel accept failed"),
        }
    }
}

async fn carry(endpoint: Endpoint, mut tcp: TcpStream, to: EndpointAddr) -> Result<()> {
    let span = info_span!(
        "tunnel",
        peer = %to.id.fmt_short(),
        alpn = %String::from_utf8_lossy(ALPN),
    );
    async move {
        let connection = endpoint
            .connect(to, ALPN)
            .await
            .context("dialing the log host")?;
        info!("tunnel up");
        let (send, recv) = connection.open_bi().await.context("opening a stream")?;
        let mut stream = tokio::io::join(recv, send);
        tokio::io::copy_bidirectional(&mut tcp, &mut stream).await?;
        Ok(())
    }
    .instrument(span)
    .await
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
        let router = serve(server.clone(), broker);
        let to = server.addr();

        let client = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
            .relay_mode(iroh::RelayMode::Disabled)
            .bind()
            .await?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let local = listener.local_addr()?;
        tokio::spawn(run(client, listener, to));

        let mut tcp = TcpStream::connect(local).await?;
        tcp.write_all(b"over the log").await?;
        let mut buf = [0u8; 12];
        tcp.read_exact(&mut buf).await?;
        assert_eq!(&buf, b"over the log");

        router.shutdown().await?;
        Ok(())
    }
}
