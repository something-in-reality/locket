//! ssh over the mesh: network on every host accepts `012/ssh/0` and pipes each
//! stream to the local sshd. The last hop is loopback; every inter-host byte
//! crossed iroh. Forwarding is `tunnel::serve` — this module is only the
//! constants that name the service.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

pub const ALPN: &[u8] = b"012/ssh/0";

/// sshd's loopback socket — a constant of the system, like the log broker's port.
pub const ADDR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 22);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tunnel::serve;
    use anyhow::Result;
    use tokio::net::TcpListener;

    // The path a `palm ssh` client's bytes take: iroh bidi stream → loopback
    // TCP, with an echo standing in for sshd.
    #[tokio::test]
    async fn bytes_round_trip_to_sshd() -> Result<()> {
        let echo = TcpListener::bind("127.0.0.1:0").await?;
        let sshd = echo.local_addr()?;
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
        let router = serve(server.clone(), [(ALPN, sshd)]);
        let to = server.addr();

        let client = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
            .relay_mode(iroh::RelayMode::Disabled)
            .bind()
            .await?;
        let conn = client.connect(to, ALPN).await?;
        let (mut send, mut recv) = conn.open_bi().await?;
        send.write_all(b"over the mesh").await?;
        let mut buf = [0u8; 13];
        recv.read_exact(&mut buf).await?;
        assert_eq!(&buf, b"over the mesh");

        router.shutdown().await?;
        Ok(())
    }
}
