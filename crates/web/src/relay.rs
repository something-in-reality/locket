//! The relay of a public host.

use std::{future::ready, io, sync::Arc};

use iroh_relay::server::{Access, AccessControl, ClientRequest, RelayConfig, Server, ServerConfig};
use locket_core::relay_token;

use crate::Web;

/// Accepts the machines that send this token.
#[derive(Debug)]
struct Token(String);

impl AccessControl for Token {
    // r[relay.members]
    fn on_connect(&self, request: &ClientRequest) -> impl Future<Output = Access> {
        ready(match request.auth_token() {
            Some(token) if token == self.0 => Access::Allow,
            _ => Access::Deny { reason: None },
        })
    }
}

impl Web {
    /// Runs a relay at `listener` until the server is dropped.
    pub(crate) async fn relay(&self, listener: tokio::net::TcpListener) -> io::Result<Server> {
        let mut relay = RelayConfig::from_http_listener(listener.into_std()?)?;
        relay.access = Arc::new(Token(relay_token(&self.credential.locket)));
        // The default has a size of 56 MB.
        relay.key_cache_capacity = Some(1024);
        let mut config = ServerConfig::default();
        config.relay = Some(relay);
        Server::spawn(config).await.map_err(io::Error::other)
    }
}
