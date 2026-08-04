//! The local-broker bridge: [`Forward`] pipes every stream accepted on a
//! service ALPN to the foreign server's loopback socket — a cluster service's
//! server adapted on the host that runs it. The only place a service's wire
//! touches loopback; everywhere else it crosses the mesh.

use std::net::SocketAddr;

use anyhow::{Context, Result};
use mesh::endpoint::{Connection, RecvStream, SendStream};
use mesh::{AcceptError, ProtocolHandler};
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

async fn pipe(send: SendStream, recv: RecvStream, addr: SocketAddr) -> Result<()> {
    let mut tcp = TcpStream::connect(addr)
        .await
        .with_context(|| format!("dialing {addr}"))?;
    let mut stream = tokio::io::join(recv, send);
    tokio::io::copy_bidirectional(&mut tcp, &mut stream).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use anyhow::Result;
    use iroh::endpoint::presets;
    use iroh::{Endpoint, EndpointAddr, RelayMode};
    use mesh::Handlers;
    use std::net::Ipv4Addr;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    /// A relayless endpoint on loopback: the test exercises the pipe, not
    /// reachability.
    async fn local_endpoint() -> Result<Endpoint> {
        Ok(Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .bind_addr((Ipv4Addr::LOCALHOST, 0))?
            .bind()
            .await?)
    }

    /// The whole local-broker path on loopback: a TCP server standing in for
    /// the broker, [`Forward`] serving its ALPN, and a peer's bidi stream
    /// reading back what the server answered.
    #[tokio::test]
    async fn a_stream_reaches_the_loopback_server_and_back() -> Result<()> {
        let broker = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let at = broker.local_addr()?;
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = broker.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 4];
                    socket.read_exact(&mut buf).await.unwrap();
                    socket.write_all(b"pong").await.unwrap();
                    assert_eq!(&buf, b"ping");
                });
            }
        });

        let server = local_endpoint().await?;
        let addr = EndpointAddr::new(server.id()).with_ip_addr(server.bound_sockets()[0]);
        let router = Handlers::new()
            .route("test/bridge", Forward::to(at))
            .serve(server)?;

        let peer = local_endpoint().await?;
        let conn = peer.connect(addr, b"test/bridge").await?;
        let (mut send, mut recv) = conn.open_bi().await?;
        send.write_all(b"ping").await?;
        let mut buf = [0u8; 4];
        recv.read_exact(&mut buf).await?;
        assert_eq!(&buf, b"pong");

        conn.close(0u32.into(), b"done");
        router.shutdown().await?;
        peer.close().await;
        Ok(())
    }
}
