//! mesh: the 012 iroh mesh, from both edges — palm binds a throwaway endpoint
//! to dial a peer, the member daemon binds its own from the key it keeps.
//! Beside it, the medium's wire format (`enroll`), which palm writes and the
//! daemon reads.

pub mod enroll;
pub mod ssh;

use anyhow::{Context, Result};
use iroh::endpoint::presets;
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMap, RelayMode, RelayUrl, SecretKey};

/// Where the mesh homes: n0's public set, or the cluster's own relay. Parsed
/// once at each edge from the `"default"`-or-url string the lock and medium
/// spell.
#[derive(Debug, Clone)]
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
}

/// The dialable address of an endpoint: its id, plus the owned relay when the
/// cluster has one. Under the default set, n0's discovery resolves the peer's
/// home — no relay guess rides the address.
pub fn addr(relay: Option<&Relay>, id: EndpointId) -> EndpointAddr {
    match relay {
        Some(Relay::Owned(url)) => EndpointAddr::new(id).with_relay_url(url.clone()),
        _ => EndpointAddr::new(id),
    }
}

/// Bind an endpoint under `secret`'s identity at `port` — 0 for an ephemeral
/// socket, the member's fixed one where the firewall must name it.
/// `"default"` takes iroh's whole n0 preset — publish and resolve through n0's
/// discovery; an owned relay stays minimal, nothing published anywhere. No
/// protocol is accepted here; a caller that serves one mounts its own router.
/// mDNS falls back gracefully where multicast is unavailable (cloud hosts,
/// build sandboxes).
pub async fn endpoint(secret: SecretKey, relay: Option<&Relay>, port: u16) -> Result<Endpoint> {
    let builder = || -> Result<_> {
        match relay {
            Some(Relay::Default) => Endpoint::builder(presets::N0),
            Some(Relay::Owned(url)) => Endpoint::builder(presets::Minimal)
                .relay_mode(RelayMode::Custom(RelayMap::from(url.clone()))),
            None => Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled),
        }
        .secret_key(secret.clone())
        .bind_addr((std::net::Ipv4Addr::UNSPECIFIED, port))
        .context("binding the mesh port")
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

/// Dial `id`, taking the relay along.
pub async fn dial(
    ep: &Endpoint,
    id: &str,
    relay: Option<&Relay>,
    alpn: &[u8],
) -> Result<iroh::endpoint::Connection> {
    let id = id
        .parse()
        .with_context(|| format!("`{id}` is not an endpoint id"))?;
    ep.connect(addr(relay, id), alpn)
        .await
        .context("dialing — is the peer on this network?")
}
