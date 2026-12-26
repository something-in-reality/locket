//! The relay of a public host, and the use of the relays.

use std::{
    collections::BTreeSet,
    future::ready,
    io,
    net::{IpAddr, Ipv6Addr, SocketAddr},
    sync::Arc,
};

use iroh::{Endpoint, RelayConfig, RelayUrl};
use iroh_relay::server::{self, Access, AccessControl, ClientRequest, Server, ServerConfig};
use locket_core::{Address, HostName, relay_token};

use crate::{Site, state::State};

/// Accepts the machines that send this token.
#[derive(Debug)]
struct Token(String);

impl AccessControl for Token {
    // r[relay.members]
    fn on_connect(&self, request: &ClientRequest) -> impl Future<Output = Access> {
        ready(if request.auth_token().as_ref() == Some(&self.0) {
            Access::Allow
        } else {
            Access::Deny { reason: Some("this machine is not a member of the locket".into()) }
        })
    }
}

impl Site {
    /// Runs a relay at `port` until the server is dropped.
    pub(crate) async fn relay(&self, port: u16) -> io::Result<Server> {
        let mut relay = server::RelayConfig::new((Ipv6Addr::UNSPECIFIED, port));
        relay.access = Arc::new(Token(relay_token(&self.credential.locket)));
        // The default has a size of 56 MB.
        relay.key_cache_capacity = Some(1024);
        let mut config = ServerConfig::default();
        config.relay = Some(relay);
        Server::spawn(config).await.map_err(io::Error::other)
    }

    /// Uses the relays of the public hosts, beside those with which the endpoint was created.
    pub(crate) async fn use_relays(&self, endpoint: &Endpoint, port: u16) {
        let (mut state, mut used) = (self.state.subscribe(), BTreeSet::new());
        loop {
            let relays = relays(&state.borrow_and_update(), port);
            for url in relays.difference(&used) {
                let token = relay_token(&self.credential.locket);
                let relay = RelayConfig::new(url.clone(), None).with_auth_token(token);
                endpoint.insert_relay(url.clone(), Arc::new(relay)).await;
            }
            for url in used.difference(&relays) {
                endpoint.remove_relay(url).await;
            }
            used = relays;
            let _ = state.changed().await;
        }
    }
}

/// Returns the URLs of the relays of the public hosts whose addresses are known.
fn relays(state: &State, port: u16) -> BTreeSet<RelayUrl> {
    let url = |host: &HostName| {
        let Address { ipv4, ipv6 } = state.addresses.get(host)?;
        let address = ipv4.as_ref().or(ipv6.as_ref())?.parse::<IpAddr>().ok()?;
        format!("http://{}", SocketAddr::new(address, port)).parse().ok()
    };
    state.public.iter().filter_map(url).collect()
}
