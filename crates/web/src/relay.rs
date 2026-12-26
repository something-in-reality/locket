//! The relay of a public host, and the use of the relays.

use std::{
    future::ready,
    io,
    net::{IpAddr, Ipv6Addr, SocketAddr},
    sync::Arc,
};

use iroh::RelayUrl;
use iroh_relay::server::{Access, AccessControl, ClientRequest, RelayConfig, Server, ServerConfig};
use locket_core::{Address, HostName, relay_token};

use crate::{Site, state::State};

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

impl Site {
    /// Runs a relay at `port` until the server is dropped.
    pub(crate) async fn relay(&self, port: u16) -> io::Result<Server> {
        let mut relay = RelayConfig::new((Ipv6Addr::UNSPECIFIED, port));
        relay.access = Arc::new(Token(relay_token(&self.credential.locket)));
        // The default has a size of 56 MB.
        relay.key_cache_capacity = Some(1024);
        let mut config = ServerConfig::default();
        config.relay = Some(relay);
        Server::spawn(config).await.map_err(io::Error::other)
    }
}

/// Returns the URLs of the relays of the public hosts whose addresses are known.
pub(crate) fn relays(state: &State, port: u16) -> Vec<RelayUrl> {
    let url = |host: &HostName| {
        let Address { ipv4, ipv6 } = state.addresses.get(host)?;
        let address = ipv4.as_ref().or(ipv6.as_ref())?.parse::<IpAddr>().ok()?;
        format!("http://{}", SocketAddr::new(address, port)).parse().ok()
    };
    state.public.iter().filter_map(url).collect()
}
