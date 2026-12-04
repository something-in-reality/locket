//! The locket's relay: iroh's relay server in the edge's process, reached by its name on 443
//! through the edge, admitting the locket's principals alone ([`Principals`]).

use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::Arc;

use client::control::admission::Admission;
use client::identity::{Credential, EndpointId, Unit};
use iroh_relay::server::{
    Access, AccessControl, CertConfig, ClientRequest, QuicConfig, RelayConfig, Server,
    ServerConfig, SpawnError, TlsConfig,
};
use rustls::ServerConfig as Tls;
use tokio::sync::watch;
use tokio_rustls_acme::acme::ACME_TLS_ALPN_NAME;
use tracing::debug;

use crate::config::Relay;
use crate::edge::Connected;

/// Starts the relay of `relay` under `tls`, the edge's TLS configuration of its name, admitting
/// as `principals` does: its HTTPS on a port of 127.0.0.1, which the edge passes the relay's
/// connections to, and its QUIC address discovery on `relay.quic` of every address, under the
/// same certificate.
///
/// # Errors
///
/// [`SpawnError`] if a socket cannot be bound or the TLS configuration does not serve QUIC.
pub(crate) async fn spawn(
    relay: &Relay,
    tls: &Tls,
    principals: Principals,
) -> Result<Server, SpawnError> {
    let mut tls = tls.clone();
    tls.alpn_protocols = vec![b"http/1.1".to_vec(), ACME_TLS_ALPN_NAME.to_vec()];
    let loopback = (Ipv4Addr::LOCALHOST, 0);
    // The plain HTTP listener of the relay's captive portal, unreached: the edge answers it on 80.
    let mut server = RelayConfig::new(loopback);
    server.tls = Some(TlsConfig::new(
        loopback,
        CertConfig::Manual { server_config: tls },
    ));
    server.access = Arc::new(principals);
    let mut config = ServerConfig::default();
    config.relay = Some(server);
    config.quic = Some(QuicConfig::new((Ipv6Addr::UNSPECIFIED, relay.quic)));
    Server::spawn(config).await
}

/// Who the locket's relay admits: by the admission of the unit's client once it has connected
/// ([`Admission::relays`]: a principal of the newest `Declaration`, or an operator whose relay
/// auth token is the locket key's signature over its id), and before that by an admission of no
/// `Declaration`, which admits such an operator alone; and at any time the unit itself and the
/// store hosts its credential names, through which it connects.
#[derive(Debug)]
pub(crate) struct Principals {
    unit: EndpointId,
    stores: Vec<EndpointId>,
    unconnected: Admission,
    connected: watch::Receiver<Option<Arc<Connected>>>,
}

impl Principals {
    /// Returns the principals of the unit of `credential`, by its client's admission once
    /// `connected` holds it.
    pub(crate) fn new(
        credential: &Credential<Unit>,
        connected: watch::Receiver<Option<Arc<Connected>>>,
    ) -> Principals {
        Principals {
            unit: credential.seed().id().into(),
            stores: credential
                .stores()
                .iter()
                .copied()
                .map(Into::into)
                .collect(),
            unconnected: Admission::new(credential.locket()),
            connected,
        }
    }

    /// Returns whether `endpoint`, carrying `token`, may connect to the relay.
    fn admits(&self, endpoint: &EndpointId, token: Option<&str>) -> bool {
        if *endpoint == self.unit || self.stores.contains(endpoint) {
            return true;
        }
        match &*self.connected.borrow() {
            Some(connected) => connected.relays(endpoint, token),
            None => self.unconnected.relays(endpoint, token),
        }
    }
}

impl AccessControl for Principals {
    async fn on_connect(&self, request: &ClientRequest) -> Access {
        let endpoint = request.endpoint_id();
        if self.admits(&endpoint, request.auth_token().as_deref()) {
            Access::Allow
        } else {
            debug!(%endpoint, "refused relay connection");
            Access::Deny { reason: None }
        }
    }
}
