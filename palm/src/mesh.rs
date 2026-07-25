//! mesh: dial, enroll, bridge. palm's edge onto the 012 iroh mesh — bind an
//! endpoint, dial a peer, and the relay it homes on. palm shares this shape
//! with the member daemon but no code — the lock and the key are the only
//! contracts between them.

pub mod enroll;
pub mod ssh;

use anyhow::{Context, Result};
use iroh::endpoint::presets;
use iroh::{Endpoint, EndpointAddr, RelayMap, RelayMode, RelayUrl, SecretKey};

/// Where the mesh homes: n0's public set, or the cluster's own relay. Parsed
/// once at each edge from the `"default"`-or-url string the lock and medium
/// spell.
pub enum Relay {
    Default,
    Owned(RelayUrl),
}

impl Relay {
    /// Parse the relay as the lock and medium write it: `"default"` for n0's
    /// set, otherwise a relay url.
    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "default" => Relay::Default,
            url => Relay::Owned(
                url.parse()
                    .with_context(|| format!("`{url}` is not a relay url"))?,
            ),
        })
    }

    /// Parse an optional relay string; `None` stays `None`.
    pub fn parse_opt(s: Option<&str>) -> Result<Option<Self>> {
        s.map(Relay::parse).transpose()
    }

    /// Attach the relay to a dial address. Only the owned relay is an
    /// address; under the default set, n0's discovery resolves the peer's
    /// home — dials carry no relay guess.
    fn attach(&self, addr: EndpointAddr) -> EndpointAddr {
        match self {
            Relay::Owned(url) => addr.with_relay_url(url.clone()),
            Relay::Default => addr,
        }
    }
}

/// Bind an ephemeral endpoint: the given relay, mDNS for the same-LAN case.
/// `"default"` takes iroh's whole n0 preset — publish and resolve through
/// n0's discovery; that is what leaning on n0 means. An owned relay stays
/// minimal: nothing published anywhere. `port` fixes the socket when set
/// (a session that accepts); otherwise ephemeral. mDNS falls back gracefully
/// where multicast is unavailable.
pub async fn endpoint(
    relay: Option<&Relay>,
    alpns: Vec<Vec<u8>>,
    port: Option<u16>,
) -> Result<Endpoint> {
    bind(None, relay, alpns, port).await
}

/// [`endpoint`] with the identity supplied — a session whose id must outlive
/// the process: the enroll session, whose installer keeps dialing the id its
/// medium named.
pub async fn endpoint_with_key(
    secret: SecretKey,
    relay: Option<&Relay>,
    alpns: Vec<Vec<u8>>,
    port: Option<u16>,
) -> Result<Endpoint> {
    bind(Some(secret), relay, alpns, port).await
}

async fn bind(
    secret: Option<SecretKey>,
    relay: Option<&Relay>,
    alpns: Vec<Vec<u8>>,
    port: Option<u16>,
) -> Result<Endpoint> {
    let builder = || -> Result<_> {
        let b = match relay {
            Some(Relay::Default) => Endpoint::builder(presets::N0),
            Some(Relay::Owned(url)) => Endpoint::builder(presets::Minimal)
                .relay_mode(RelayMode::Custom(RelayMap::from(url.clone()))),
            None => Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled),
        }
        .alpns(alpns.clone());
        let b = match &secret {
            Some(key) => b.secret_key(key.clone()),
            None => b,
        };
        Ok(match port {
            Some(port) => b
                .bind_addr((std::net::Ipv4Addr::UNSPECIFIED, port))
                .context("binding the session port")?,
            None => b,
        })
    };
    match builder()?
        .address_lookup(iroh_mdns_address_lookup::MdnsAddressLookup::builder())
        .bind()
        .await
    {
        Ok(endpoint) => Ok(endpoint),
        Err(e) => {
            tracing::warn!(error = %e, "mdns unavailable — no local discovery");
            builder()?.bind().await.context("binding iroh endpoint")
        }
    }
}

/// Dial `id` at its known socket addresses, taking the relay along.
pub async fn dial(
    ep: &Endpoint,
    id: &str,
    addrs: &[std::net::SocketAddr],
    relay: Option<&Relay>,
    alpn: &[u8],
) -> Result<iroh::endpoint::Connection> {
    let id = id
        .parse()
        .with_context(|| format!("`{id}` is not an endpoint id"))?;
    let mut addr = EndpointAddr::new(id);
    for a in addrs {
        addr = addr.with_ip_addr(*a);
    }
    if let Some(relay) = relay {
        addr = relay.attach(addr);
    }
    ep.connect(addr, alpn)
        .await
        .context("dialing — is the peer on this network?")
}
