//! The at-home bridge: [`Forward`] pipes every stream accepted on a service
//! ALPN to the foreign server's loopback socket — sshd on every member, a
//! cluster service's server at its home. The only place a service's wire
//! touches loopback; everywhere else it crosses the mesh.

use std::net::SocketAddr;

use anyhow::{Context, Result};
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use tokio::net::TcpStream;

/// Pipe every stream on one ALPN to the loopback socket behind it. One bidi
/// stream is one client connection.
#[derive(Debug, Clone)]
pub struct Forward {
    addr: SocketAddr,
}

impl Forward {
    pub fn to(addr: SocketAddr) -> Self {
        Self { addr }
    }
}

impl ProtocolHandler for Forward {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        // The loop ends when the peer's connection does.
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
