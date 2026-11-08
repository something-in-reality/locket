//! [`Admission`]: who reaches the host's endpoint, over every protocol it serves.

use std::collections::BTreeSet;

use identity::{Cluster, EndpointId, Id};
use iroh::endpoint::{AfterHandshakeOutcome, Connection, EndpointHooks, Side, VarInt};
use lock::role::Topology;
use tracing::debug;

/// The application error code of a connection the host closes: its endpoint is outside the
/// cluster.
const NOT_ADMITTED: VarInt = VarInt::from_u32(1);

/// The endpoints the host admits: the cluster's members and the cluster's endpoint, the
/// operator's. A host without a topology, on the generic image, admits the cluster's endpoint
/// alone.
///
/// It is the endpoint's hook after the handshake, so it covers every protocol the host's router
/// serves. Connections the host opens pass.
#[derive(Debug)]
pub(crate) struct Admission(BTreeSet<EndpointId>);

impl Admission {
    /// Returns the admission of `topology`'s members and the cluster `cluster`.
    pub(crate) fn new(topology: Option<&Topology>, cluster: Id<Cluster>) -> Self {
        let members = topology
            .into_iter()
            .flat_map(|topology| topology.members.iter().copied().map(EndpointId::from));
        Admission(
            members
                .chain(std::iter::once(EndpointId::from(cluster)))
                .collect(),
        )
    }
}

impl EndpointHooks for Admission {
    async fn after_handshake(&self, connection: &Connection) -> AfterHandshakeOutcome {
        let remote = connection.remote_id();
        if connection.side() == Side::Client || self.0.contains(&remote) {
            return AfterHandshakeOutcome::Accept;
        }
        debug!(%remote, "closing a connection from outside the cluster");
        AfterHandshakeOutcome::Reject {
            error_code: NOT_ADMITTED,
            reason: b"not admitted".to_vec(),
        }
    }
}
