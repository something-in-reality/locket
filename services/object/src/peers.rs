//! The other object hosts: an input, never a discovery. A host reads them
//! from the topology its closure was rendered with and holds them as a value.

use anyhow::Result;
use identity::EndpointId;
use mesh::EndpointAddr;
use protocol::Topology;

/// Where blobs come from, in the order to ask, and whether this host is one
/// of the places they come from. Constructed from what the caller was told —
/// nothing here is learned from a peer, and nothing is written down.
#[derive(Clone, Debug, Default)]
pub struct Peers {
    others: Vec<EndpointAddr>,
    hosting: bool,
}

impl Peers {
    /// The object hosts a [`Topology`] names, read against `local_id`.
    pub fn of(topology: &Topology, local_id: EndpointId) -> Result<Self> {
        Ok(Self::among(
            topology
                .object_endpoints()?
                .into_iter()
                .map(EndpointAddr::new),
            local_id,
        ))
    }

    /// The same read over an explicit list; [`of`](Peers::of) is the wire's
    /// spelling of it. An address carrying more than an id is the caller's to
    /// supply and this crate's to use verbatim.
    pub fn among(hosts: impl IntoIterator<Item = EndpointAddr>, local_id: EndpointId) -> Self {
        let mut peers = Self::default();
        for host in hosts {
            if host.id == local_id {
                peers.hosting = true;
            } else {
                peers.others.push(host);
            }
        }
        peers
    }

    /// Whether this host runs the object service — read from its own presence
    /// in the host list, never a flag of its own.
    pub fn hosting(&self) -> bool {
        self.hosting
    }

    /// The hosts to ask, in declaration order. Empty, a blob this host lacks
    /// is simply one it does not have.
    pub fn others(&self) -> &[EndpointAddr] {
        &self.others
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn endpoint(n: u8) -> EndpointId {
        identity::SecretKey::from_bytes(&[n; 32]).public()
    }

    /// The two questions one list answers: who to ask, and whether we are
    /// asked. Order is the declaration's.
    #[test]
    fn a_host_reads_its_own_role_out_of_the_host_list() {
        let peers = Peers::of(
            &Topology::of(&[endpoint(1)], &[endpoint(2), endpoint(3)]),
            endpoint(3),
        )
        .unwrap();
        assert!(peers.hosting());
        assert_eq!(
            peers.others().iter().map(|a| a.id).collect::<Vec<_>>(),
            [endpoint(2)]
        );

        let peers = Peers::of(
            &Topology::of(&[endpoint(1)], &[endpoint(2), endpoint(3)]),
            endpoint(1),
        )
        .unwrap();
        assert!(!peers.hosting());
        assert_eq!(peers.others().len(), 2);
    }

    #[test]
    fn a_malformed_topology_is_refused() {
        let topology = Topology {
            log: vec![],
            object: vec![vec![7; 31]],
        };
        assert!(Peers::of(&topology, endpoint(1)).is_err());
    }
}
