//! The 012 network: endpoint construction and the static roster. A host binds its
//! derived key and joins the network; wide-area addressing comes entirely from
//! the roster — no lookup service exists; mDNS finds same-LAN peers
//! opportunistically. There is no host-to-host request channel here:
//! interaction is the log's, never a side channel.

use std::path::Path;

use anyhow::{Context, Result, anyhow};
use iroh::endpoint::presets;
use iroh::{RelayMap, RelayMode};

pub use iroh::{Endpoint, EndpointAddr, EndpointId, RelayUrl, SecretKey};

// ---------------------------------------------------------------------------
// Roster: the cluster as dialing material. The dialing surface (peers and
// their addresses) awaits its first protocol consumer; irohd binds and joins
// but dials no one yet.

/// One peer as the roster declares it: a name and the key the name dials to.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct Peer {
    pub name: String,
    pub id: EndpointId,
}

/// Every peer a process may dial, plus the relay they all home to. The
/// roster is rendered from the lock; holding one is the only addressing
/// knowledge any 012 process has.
#[derive(Debug, Clone)]
pub struct Roster {
    #[allow(dead_code)]
    pub peers: Vec<Peer>,
    pub relay: Option<RelayUrl>,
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
            .map(|url| {
                url.parse::<RelayUrl>()
                    .with_context(|| format!("`{url}` is not a relay url"))
            })
            .transpose()?;
        Ok(Roster { peers, relay })
    }

    /// The dialable address of a roster peer: its key plus the cluster relay.
    #[allow(dead_code)]
    pub fn addr_for(&self, peer: &Peer) -> EndpointAddr {
        let mut addr = EndpointAddr::new(peer.id);
        if let Some(url) = &self.relay {
            addr = addr.with_relay_url(url.clone());
        }
        addr
    }

    /// The dialable address of a named peer, or `None` when the roster has no
    /// peer by that name.
    #[allow(dead_code)]
    pub fn addr_of(&self, name: &str) -> Option<EndpointAddr> {
        self.peers
            .iter()
            .find(|p| p.name == name)
            .map(|p| self.addr_for(p))
    }
}

// ---------------------------------------------------------------------------
// Endpoint: the one shape every 012 process binds.

/// Binds an endpoint: identity from a derived protocol key, relay from the
/// roster, mDNS for same-LAN peers. The host joins the network for presence
/// and outbound dialing; no protocol is accepted here. No lookup service
/// beyond the local network — wide-area addressing comes entirely from the
/// roster.
///
/// mDNS is opportunistic: networks without multicast (cloud datacenters,
/// build sandboxes) get an endpoint without it; the roster and relay carry
/// reachability either way.
pub async fn endpoint(secret: SecretKey, relay: Option<&RelayUrl>) -> Result<Endpoint> {
    let builder = || {
        let relay_mode = match relay {
            Some(url) => RelayMode::Custom(RelayMap::from(url.clone())),
            None => RelayMode::Disabled,
        };
        Endpoint::builder(presets::Minimal)
            .secret_key(secret.clone())
            .relay_mode(relay_mode)
    };
    match builder()
        .address_lookup(iroh_mdns_address_lookup::MdnsAddressLookup::builder())
        .bind()
        .await
    {
        Ok(endpoint) => Ok(endpoint),
        Err(e) => {
            tracing::warn!("mdns unavailable, continuing without local discovery: {e}");
            builder().bind().await.context("binding iroh endpoint")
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
