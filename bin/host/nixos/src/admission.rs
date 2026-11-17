//! [`Admission`]: who reaches the host's endpoint, over every protocol its router serves.

use std::collections::BTreeSet;

use identity::EndpointId;
use iroh::endpoint::{AfterHandshakeOutcome, Connection, EndpointHooks, Side, VarInt};
use tokio::sync::watch;
use tracing::debug;

/// The application error code of a connection the host closes: its endpoint is outside the
/// admitted set.
const NOT_ADMITTED: VarInt = VarInt::from_u32(1);

/// The endpoint's hook after the handshake: it accepts an incoming connection from an endpoint the
/// admitted set holds as the connection opens, and closes every other. Connections the host opens
/// pass.
#[derive(Debug)]
pub(crate) struct Admission(watch::Receiver<BTreeSet<EndpointId>>);

impl Admission {
    /// Returns the admission of the endpoints `admitted` holds.
    pub(crate) fn new(admitted: watch::Receiver<BTreeSet<EndpointId>>) -> Self {
        Admission(admitted)
    }
}

impl EndpointHooks for Admission {
    async fn after_handshake(&self, connection: &Connection) -> AfterHandshakeOutcome {
        let remote = connection.remote_id();
        if connection.side() == Side::Client || self.0.borrow().contains(&remote) {
            return AfterHandshakeOutcome::Accept;
        }
        debug!(%remote, "closing a connection from outside the cluster");
        AfterHandshakeOutcome::Reject {
            error_code: NOT_ADMITTED,
            reason: b"not admitted".to_vec(),
        }
    }
}
