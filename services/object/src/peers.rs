//! The other object hosts: an input, never a discovery. A host reads them
//! from the topology its closure was rendered with and holds them as a value.

use identity::EndpointId;
use protocol::Topology;

/// Where blobs come from, in the order to ask, and whether this host is one of
/// the places they come from.
///
/// Constructed from what the caller was told: nothing here is learned from a
/// peer, and nothing is written down. It iterates the hosts to ask, which is
/// what makes it the blob store's own `ContentDiscovery` through that trait's
/// blanket impl — the peer set the downloader tries, in declaration order.
#[derive(Clone, Debug, Default)]
pub(crate) struct Peers {
    others: Vec<EndpointId>,
    hosting: bool,
}

impl Peers {
    /// Returns the object hosts a [`Topology`] names, read against
    /// `endpoint`. With none named yet, nobody to ask and no role to run.
    pub(crate) fn read(topology: Option<&Topology>, endpoint: EndpointId) -> Self {
        topology.map_or_else(Self::default, |topology| {
            Self::among(topology.object.iter().copied(), endpoint)
        })
    }

    /// Returns the same read over an explicit list; [`read`](Peers::read) is
    /// the wire's spelling of it.
    pub(crate) fn among(hosts: impl IntoIterator<Item = EndpointId>, endpoint: EndpointId) -> Self {
        let mut peers = Self::default();
        for host in hosts {
            if host == endpoint {
                peers.hosting = true;
            } else {
                peers.others.push(host);
            }
        }
        peers
    }

    /// Returns whether this host runs the object service: read from its own
    /// presence in the host list, never a flag of its own.
    pub(crate) fn hosting(&self) -> bool {
        self.hosting
    }

    /// Returns the hosts to ask, in declaration order.
    ///
    /// Empty, a blob this host lacks is simply one it does not have.
    pub(crate) fn others(&self) -> &[EndpointId] {
        &self.others
    }
}

/// The object hosts as the newest `Deploy` names them, read at each moment of
/// use.
///
/// The topology is written through by whoever folds the deploys; this host's
/// role and the hosts it asks are both derived from it, so a host the
/// declaration promotes at runtime starts pulling on its next tick and one
/// demoted stops on the same wake.
#[derive(Clone, Debug)]
pub(crate) struct Watch {
    topology: tokio::sync::watch::Receiver<Option<Topology>>,
    endpoint: EndpointId,
}

impl Watch {
    /// Returns the watch over `topology`, read against `endpoint`.
    pub(crate) fn new(
        topology: tokio::sync::watch::Receiver<Option<Topology>>,
        endpoint: EndpointId,
    ) -> Self {
        Self { topology, endpoint }
    }

    /// Returns the object hosts as they are now.
    pub(crate) fn peers(&self) -> Peers {
        Peers::read(self.topology.borrow().as_ref(), self.endpoint)
    }
}

/// The hosts to ask, in declaration order: what the downloader reads a peer
/// set as.
impl IntoIterator for Peers {
    type Item = EndpointId;
    type IntoIter = std::vec::IntoIter<EndpointId>;

    fn into_iter(self) -> Self::IntoIter {
        self.others.into_iter()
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
        let topology = Topology {
            log: vec![endpoint(1)],
            object: vec![endpoint(2), endpoint(3)],
            ..Topology::default()
        };
        let peers = Peers::read(Some(&topology), endpoint(3));
        assert!(peers.hosting());
        assert_eq!(peers.others(), [endpoint(2)]);

        let peers = Peers::read(Some(&topology), endpoint(1));
        assert!(!peers.hosting());
        assert_eq!(peers.others().len(), 2);

        // No Deploy names a topology yet: nobody to ask, and no role to run.
        let peers = Peers::read(None, endpoint(1));
        assert!(!peers.hosting());
        assert!(peers.others().is_empty());
    }

    // The peer set is what the downloader asks, in the order declared: the
    // blanket `ContentDiscovery` impl reads exactly this iteration.
    #[test]
    fn peers_iterate_the_hosts_to_ask() {
        let peers = Peers::among([endpoint(2), endpoint(3), endpoint(4)], endpoint(3));
        assert_eq!(
            peers.into_iter().collect::<Vec<_>>(),
            [endpoint(2), endpoint(4)]
        );
    }
}
