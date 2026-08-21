//! The other object hosts: an input, never a discovery. A host reads them
//! from the topology its closure was rendered with and holds them as a value.

use crate::error::Result;
use identity::EndpointId;
use mesh::EndpointAddr;
use protocol::Topology;

/// Where blobs come from, in the order to ask, and whether this host is one of
/// the places they come from.
///
/// Constructed from what the caller was told: nothing here is learned from a
/// peer, and nothing is written down.
#[derive(Clone, Debug, Default)]
pub struct Peers {
    others: Vec<EndpointAddr>,
    hosting: bool,
}

impl Peers {
    /// Returns the object hosts a [`Topology`] names, read against
    /// `endpoint`.
    ///
    /// # Errors
    ///
    /// [`Error::Protocol`](crate::Error::Protocol) when an endpoint field is
    /// no public key.
    pub fn new(topology: &Topology, endpoint: EndpointId) -> Result<Self> {
        Ok(Self::among(
            topology
                .object_endpoints()?
                .into_iter()
                .map(EndpointAddr::new),
            endpoint,
        ))
    }

    /// Returns the same read over an explicit list; [`new`](Peers::new) is
    /// the wire's spelling of it.
    ///
    /// An address carrying more than an id is the caller's to supply and this
    /// crate's to use verbatim.
    pub fn among(hosts: impl IntoIterator<Item = EndpointAddr>, endpoint: EndpointId) -> Self {
        let mut peers = Self::default();
        for host in hosts {
            if host.id == endpoint {
                peers.hosting = true;
            } else {
                peers.others.push(host);
            }
        }
        peers
    }

    /// Returns whether this host runs the object service: read from its own
    /// presence in the host list, never a flag of its own.
    #[must_use]
    pub fn hosting(&self) -> bool {
        self.hosting
    }

    /// Returns the hosts to ask, in declaration order.
    ///
    /// Empty, a blob this host lacks is simply one it does not have.
    #[must_use]
    pub fn others(&self) -> &[EndpointAddr] {
        &self.others
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Returns the endpoint id derived from the one-byte key `n`.
    fn endpoint(n: u8) -> EndpointId {
        identity::SecretKey::from_bytes(&[n; 32]).public()
    }

    // The two questions one list answers: who to ask, and whether we are asked.
    // Order is the declaration's.
    #[test]
    fn host_reads_its_own_role_out_of_the_host_list() {
        let peers = Peers::new(
            &Topology::new(&[endpoint(1)], &[endpoint(2), endpoint(3)]),
            endpoint(3),
        )
        .unwrap();
        assert!(peers.hosting());
        assert_eq!(
            peers.others().iter().map(|a| a.id).collect::<Vec<_>>(),
            [endpoint(2)]
        );

        let peers = Peers::new(
            &Topology::new(&[endpoint(1)], &[endpoint(2), endpoint(3)]),
            endpoint(1),
        )
        .unwrap();
        assert!(!peers.hosting());
        assert_eq!(peers.others().len(), 2);
    }

    #[test]
    fn malformed_topology_is_refused() {
        let topology = Topology {
            log: vec![],
            object: vec![vec![7; 31]],
        };
        assert!(Peers::new(&topology, endpoint(1)).is_err());
    }
}
