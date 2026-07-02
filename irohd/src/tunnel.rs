//! The log tunnel: one loopback socket per host, carried over iroh. The log
//! host's irohd accepts the ALPN and forwards streams to local iggy; every
//! other irohd listens on loopback and pipes each connection to the log host.

use std::net::SocketAddr;

use anyhow::{Context, Result};
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use tokio::net::{TcpListener, TcpStream};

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
        // One bidi stream is one broker connection; the loop ends when the
        // peer's connection does.
        while let Ok((send, recv)) = connection.accept_bi().await {
            let addr = self.addr;
            tokio::spawn(async move {
                if let Err(e) = pipe(send, recv, addr).await {
                    tracing::warn!("log forward: {e:#}");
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
                        tracing::warn!("log tunnel: {e:#}");
                    }
                });
            }
            Err(e) => tracing::warn!("log tunnel accept: {e}"),
        }
    }
}

async fn carry(endpoint: Endpoint, mut tcp: TcpStream, to: EndpointAddr) -> Result<()> {
    let connection = endpoint
        .connect(to, ALPN)
        .await
        .context("dialing the log host")?;
    let (send, recv) = connection.open_bi().await.context("opening a stream")?;
    let mut stream = tokio::io::join(recv, send);
    tokio::io::copy_bidirectional(&mut tcp, &mut stream).await?;
    Ok(())
}
