//! The 012 mesh: endpoint construction and the static roster. Wide-area
//! addressing comes from the roster only — no lookup service.

use std::path::Path;

use anyhow::{Context, Result, anyhow};
use iroh::endpoint::presets;
use iroh::{RelayMap, RelayMode};

pub use iroh::{Endpoint, EndpointAddr, EndpointId, RelayUrl, SecretKey};

// ---------------------------------------------------------------------------
// Roster: every cluster member as dialing material.

/// One member as the roster declares it: a name and the key the name dials to.
#[derive(Debug, Clone)]
pub struct Member {
    pub name: String,
    pub id: EndpointId,
}

/// Every cluster member — this process included — plus the relay they all
/// home to. The roster is rendered from the lock; holding one is the only
/// addressing knowledge any 012 process has.
#[derive(Debug, Clone)]
pub struct Roster {
    pub members: Vec<Member>,
    pub relay: Option<Relay>,
}

/// The cluster's relay declaration: n0's public set, or our own machine.
#[derive(Debug, Clone)]
pub enum Relay {
    Default,
    Owned(RelayUrl),
}

impl Relay {
    /// Parse the relay as the config and the medium both write it:
    /// `"default"` for n0's set, otherwise a relay url.
    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "default" => Relay::Default,
            url => Relay::Owned(
                url.parse::<RelayUrl>()
                    .with_context(|| format!("`{url}` is not a relay url"))?,
            ),
        })
    }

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

impl Roster {
    /// Builds a roster from `(name, endpoint-id)` pairs as they appear in
    /// the lock and in the member config.
    pub fn parse<'a>(
        members: impl IntoIterator<Item = (&'a str, &'a str)>,
        relay: Option<&str>,
    ) -> Result<Self> {
        let members = members
            .into_iter()
            .map(|(name, id)| {
                let id = id
                    .parse()
                    .with_context(|| format!("member `{name}`: `{id}` is not an endpoint id"))?;
                Ok(Member {
                    name: name.to_string(),
                    id,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Roster {
            members,
            relay: Relay::parse_opt(relay)?,
        })
    }

    /// The roster member holding `id` — how the daemon learns its own name.
    /// The endpoint id is the identity; the name is a discovered fact for
    /// logging. A roster without this endpoint is a rendering error: the
    /// daemon must not run as a member the cluster never declared.
    pub fn identify(&self, id: EndpointId) -> Result<&Member> {
        self.members
            .iter()
            .find(|m| m.id == id)
            .with_context(|| format!("endpoint {id} is not in the roster"))
    }

    /// The dialable address of a roster member, under the cluster's relay.
    pub fn addr_for(&self, member: &Member) -> EndpointAddr {
        addr(self.relay.as_ref(), member.id)
    }

    /// The dialable address of a named member, or `None` when the roster has
    /// no member by that name.
    pub fn addr_of(&self, name: &str) -> Option<EndpointAddr> {
        self.members
            .iter()
            .find(|m| m.name == name)
            .map(|m| self.addr_for(m))
    }
}

// ---------------------------------------------------------------------------
// Endpoint: the one shape every 012 process binds.

/// The member's QUIC socket — fixed so the firewall can name it; the cluster
/// module opens exactly this and mDNS.
pub const PORT: u16 = 8012;

/// Bind an endpoint: identity from the derived key, relay from the roster,
/// mDNS for same-LAN discovery, the fixed port so inbound dials cross the
/// firewall. `"default"` takes iroh's whole n0 preset — publish and resolve
/// through n0's discovery; an owned relay stays minimal, nothing published.
/// No protocol is accepted here — presence and outbound dialing only. mDNS
/// falls back gracefully when multicast is unavailable (cloud hosts, build
/// sandboxes).
pub async fn endpoint(secret: SecretKey, relay: Option<&Relay>) -> Result<Endpoint> {
    let builder = || -> Result<_> {
        match relay {
            Some(Relay::Default) => Endpoint::builder(presets::N0),
            Some(Relay::Owned(url)) => Endpoint::builder(presets::Minimal)
                .relay_mode(RelayMode::Custom(RelayMap::from(url.clone()))),
            None => Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled),
        }
        .secret_key(secret.clone())
        .bind_addr((std::net::Ipv4Addr::UNSPECIFIED, PORT))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn id(byte: u8) -> EndpointId {
        SecretKey::from_bytes(&[byte; 32]).public()
    }

    #[test]
    fn identify_finds_the_name_our_endpoint_carries() {
        let us = id(1);
        let them = id(2);
        let roster = Roster::parse(
            [
                ("worker", them.to_string().as_str()),
                ("dev", us.to_string().as_str()),
            ],
            None,
        )
        .unwrap();
        assert_eq!(roster.identify(us).unwrap().name, "dev");
        assert_eq!(roster.identify(them).unwrap().name, "worker");
    }

    #[test]
    fn identify_fails_when_the_roster_lacks_our_endpoint() {
        let them = id(2);
        let roster = Roster::parse([("worker", them.to_string().as_str())], None).unwrap();
        let err = roster.identify(id(1)).unwrap_err();
        assert!(err.to_string().contains("not in the roster"));
    }
}
