//! ALPN → handler dispatch. The table is data registered at construction, so
//! mesh hardcodes no protocol. The NixOS daemon registers its loopback
//! bridge, embedded registers wasm guests; runtime plugs in as a handler
//! source, alongside the others.

use iroh::Endpoint;

use crate::error::{Error, Result};

pub use iroh::protocol::{AcceptError, DynProtocolHandler, ProtocolHandler, Router};

/// The handler table: which ALPN reaches which handler.
#[derive(Debug, Default)]
pub struct Handlers {
    entries: Vec<(Vec<u8>, Box<dyn DynProtocolHandler>)>,
}

impl Handlers {
    /// Returns an empty handler table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Serves `handler` on `alpn`.
    #[must_use]
    pub fn route(
        mut self,
        alpn: impl Into<Vec<u8>>,
        handler: impl Into<Box<dyn DynProtocolHandler>>,
    ) -> Self {
        self.entries.push((alpn.into(), handler.into()));
        self
    }

    /// Mounts the table on `endpoint` and starts the accept loop.
    ///
    /// Two handlers claiming one ALPN is a construction error, refused here
    /// rather than resolved by table order.
    ///
    /// # Errors
    ///
    /// [`Error::Alpn`] when two handlers claim one alpn.
    pub fn serve(self, endpoint: Endpoint) -> Result<Router> {
        let mut seen = std::collections::BTreeSet::new();
        for (alpn, _) in &self.entries {
            if !seen.insert(alpn.clone()) {
                return Err(Error::Alpn {
                    alpn: String::from_utf8_lossy(alpn).into_owned(),
                });
            }
        }
        let mut builder = Router::builder(endpoint);
        for (alpn, handler) in self.entries {
            builder = builder.accept(alpn, handler);
        }
        Ok(builder.spawn())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::endpoint::{Connection, presets};
    use iroh::{EndpointAddr, RelayMode};
    use std::net::Ipv4Addr;

    // The tests reach past this crate's surface into iroh's, so every refusal
    // on the way is carried as itself.
    type Refused = Box<dyn std::error::Error>;

    // Answers every stream with one tag byte, enough to see which handler a
    // connection reached.
    #[derive(Debug)]
    struct EchoHandler(u8);

    impl ProtocolHandler for EchoHandler {
        async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
            while let Ok((mut send, mut recv)) = connection.accept_bi().await {
                recv.read_to_end(1).await.map_err(AcceptError::from_err)?;
                send.write_all(&[self.0])
                    .await
                    .map_err(AcceptError::from_err)?;
                send.finish()?;
            }
            Ok(())
        }
    }

    // Returns a relayless endpoint on loopback: the test exercises
    // dispatch, not reachability.
    async fn local_endpoint() -> Result<Endpoint, Refused> {
        Ok(Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .bind_addr((Ipv4Addr::LOCALHOST, 0))?
            .bind()
            .await?)
    }

    #[tokio::test]
    async fn table_routes_by_alpn() -> Result<(), Refused> {
        let server = local_endpoint().await?;
        let addr = EndpointAddr::new(server.id()).with_ip_addr(server.bound_sockets()[0]);
        let router = Handlers::new()
            .route("test/a", EchoHandler(b'a'))
            .route("test/b", EchoHandler(b'b'))
            .serve(server)?;

        let client = local_endpoint().await?;
        for (alpn, tag) in [("test/a", b'a'), ("test/b", b'b')] {
            let conn = client.connect(addr.clone(), alpn.as_bytes()).await?;
            let (mut send, mut recv) = conn.open_bi().await?;
            send.write_all(b"?").await?;
            send.finish()?;
            assert_eq!(recv.read_to_end(1).await?, [tag], "alpn {alpn}");
            conn.close(0u32.into(), b"done");
        }

        // An ALPN nothing registered is refused in the handshake.
        assert!(client.connect(addr, b"test/c").await.is_err());

        router.shutdown().await?;
        client.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn double_claim_is_refused() -> Result<(), Refused> {
        let endpoint = local_endpoint().await?;
        let err = Handlers::new()
            .route("test/a", EchoHandler(b'a'))
            .route("test/a", EchoHandler(b'b'))
            .serve(endpoint.clone())
            .unwrap_err();
        assert!(err.to_string().contains("test/a"), "{err}");
        endpoint.close().await;
        Ok(())
    }
}
