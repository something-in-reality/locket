//! The 012 network: endpoint construction and the static roster. Wide-area
//! addressing comes from the roster only — no lookup service.

use std::path::Path;

use anyhow::{Context, Result, anyhow};
use iroh::endpoint::presets;
use iroh::{RelayMap, RelayMode};

pub use iroh::{Endpoint, EndpointAddr, EndpointId, RelayUrl, SecretKey};

// ---------------------------------------------------------------------------
// Roster: the cluster's known peers as dialing material.

/// One peer as the roster declares it: a name and the key the name dials to.
#[derive(Debug, Clone)]
pub struct Peer {
    pub name: String,
    pub id: EndpointId,
}

/// Every peer a process may dial, plus the relay they all home to. The
/// roster is rendered from the lock; holding one is the only addressing
/// knowledge any 012 process has.
#[derive(Debug, Clone)]
pub struct Roster {
    pub peers: Vec<Peer>,
    pub relay: Option<Relay>,
}

/// The cluster's relay declaration: n0's public set, or our own machine.
#[derive(Debug, Clone)]
pub enum Relay {
    Default,
    Owned(RelayUrl),
}

impl Roster {
    /// Builds a roster from `(name, endpoint-id)` pairs as they appear in
    /// the lock and in irohd's config.
    pub fn parse<'a>(
        peers: impl IntoIterator<Item = (&'a str, &'a str)>,
        relay: Option<&str>,
    ) -> Result<Self> {
        let peers = peers
            .into_iter()
            .map(|(name, id)| {
                let id = id
                    .parse()
                    .with_context(|| format!("peer `{name}`: `{id}` is not an endpoint id"))?;
                Ok(Peer {
                    name: name.to_string(),
                    id,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let relay = relay
            .map(|url| -> Result<Relay> {
                match url {
                    "default" => Ok(Relay::Default),
                    url => Ok(Relay::Owned(
                        url.parse::<RelayUrl>()
                            .with_context(|| format!("`{url}` is not a relay url"))?,
                    )),
                }
            })
            .transpose()?;
        Ok(Roster { peers, relay })
    }

    /// The dialable address of a roster peer: its key plus the cluster relay
    /// — the owned one, or the whole default set (the peer is homed on one
    /// of them, and iroh tries each).
    pub fn addr_for(&self, peer: &Peer) -> EndpointAddr {
        let mut addr = EndpointAddr::new(peer.id);
        match &self.relay {
            Some(Relay::Owned(url)) => addr = addr.with_relay_url(url.clone()),
            Some(Relay::Default) => {
                for url in iroh::defaults::prod::default_relay_map().urls::<Vec<_>>() {
                    addr = addr.with_relay_url(url);
                }
            }
            None => {}
        }
        addr
    }

    /// The dialable address of a named peer, or `None` when the roster has no
    /// peer by that name.
    pub fn addr_of(&self, name: &str) -> Option<EndpointAddr> {
        self.peers
            .iter()
            .find(|p| p.name == name)
            .map(|p| self.addr_for(p))
    }
}

// ---------------------------------------------------------------------------
// Endpoint: the one shape every 012 process binds.

/// irohd's QUIC socket — fixed so the firewall can name it; the cluster
/// module opens exactly this and mDNS.
pub const PORT: u16 = 8012;

/// Bind an endpoint: identity from the derived key, relay from the roster,
/// mDNS for same-LAN discovery, the fixed port so inbound dials cross the
/// firewall. No protocol is accepted here — presence and outbound dialing
/// only. mDNS falls back gracefully when multicast is unavailable (cloud
/// hosts, build sandboxes).
pub async fn endpoint(secret: SecretKey, relay: Option<&Relay>) -> Result<Endpoint> {
    let builder = || -> Result<_> {
        let relay_mode = match relay {
            Some(Relay::Default) => RelayMode::Default,
            Some(Relay::Owned(url)) => RelayMode::Custom(RelayMap::from(url.clone())),
            None => RelayMode::Disabled,
        };
        Endpoint::builder(presets::Minimal)
            .secret_key(secret.clone())
            .relay_mode(relay_mode)
            .bind_addr((std::net::Ipv4Addr::UNSPECIFIED, PORT))
            .context("binding the irohd port")
    };
    match builder()?
        .address_lookup(iroh_mdns_address_lookup::MdnsAddressLookup::builder())
        .bind()
        .await
    {
        Ok(endpoint) => Ok(endpoint),
        Err(e) => {
            tracing::warn!(error = %e, "mdns unavailable — continuing without local discovery");
            builder()?.bind().await.context("binding iroh endpoint")
        }
    }
}

/// Loads a protocol key file: 64 hex characters, as palm delivers at
/// deploy.
pub fn load_secret_key(path: &Path) -> Result<SecretKey> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading key file {}", path.display()))?;
    let bytes: [u8; 32] = hex::decode(text.trim())
        .with_context(|| format!("{} is not valid hex", path.display()))?
        .try_into()
        .map_err(|b: Vec<u8>| anyhow!("{} is {} bytes, want 32", path.display(), b.len()))?;
    Ok(SecretKey::from_bytes(&bytes))
}
