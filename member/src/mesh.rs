//! The daemon's edge onto the 012 mesh: the static roster and the key this
//! host binds with, over palm's endpoint. Wide-area addressing comes from the
//! roster only — no lookup service.

use std::path::Path;

use anyhow::{Context, Result};

pub use iroh::{Endpoint, EndpointAddr, EndpointId, SecretKey};
pub use palm::mesh::{Relay, addr, endpoint};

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

/// The member's QUIC socket — fixed so the firewall can name it; the cluster
/// module opens exactly this and mDNS.
pub const PORT: u16 = 8012;

/// This host's mesh identity, from the key file palm delivers at deploy.
pub fn load_secret_key(path: &Path) -> Result<SecretKey> {
    Ok(SecretKey::from_bytes(&*palm::seed::read_key(path)?))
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
