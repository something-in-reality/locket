//! The mesh socket: bind an endpoint under an identity, dial a peer by
//! endpoint id. Reachability is iroh's n0 defaults: relay and address lookup
//! are the library's, not cluster configuration.

use identity::{EndpointId, SecretKey};
use iroh::endpoint::presets;

use crate::error::{Error, Result};

pub use iroh::endpoint::{Connection, RecvStream, SendStream};
pub use iroh::{Endpoint, EndpointAddr};

/// Binds this identity's endpoint at `port`.
///
/// 0 for an ephemeral socket (the operator's per-invocation dial), fixed where
/// a firewall must name it.
///
/// Local peers resolve over mDNS where multicast exists; everything else uses
/// the n0 defaults.
///
/// # Errors
///
/// [`Error::Address`] when the port names no socket, and [`Error::Bind`] when
/// the endpoint does not come up.
pub async fn bind(identity: SecretKey, port: u16) -> Result<Endpoint> {
    let builder = || {
        Endpoint::builder(presets::N0)
            .secret_key(identity.clone())
            .bind_addr((std::net::Ipv4Addr::UNSPECIFIED, port))
    };
    match builder()?
        .address_lookup(iroh_mdns_address_lookup::MdnsAddressLookup::builder())
        .bind()
        .await
    {
        Ok(endpoint) => Ok(endpoint),
        Err(e) => {
            tracing::warn!(
                error = &e as &dyn std::error::Error,
                "mdns unavailable; no local discovery"
            );
            Ok(builder()?.bind().await?)
        }
    }
}

/// Dials `id` on `alpn`.
///
/// The address is the id alone; lookup and the relay do the finding.
///
/// # Errors
///
/// [`Error::Dial`] when the peer does not answer.
pub async fn dial(endpoint: &Endpoint, id: EndpointId, alpn: &[u8]) -> Result<Connection> {
    endpoint
        .connect(id, alpn)
        .await
        .map_err(|source| Error::Dial { id, source })
}
