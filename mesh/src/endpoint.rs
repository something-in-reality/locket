//! The mesh socket: bind an endpoint under an identity, dial a peer by
//! endpoint id. Reachability is iroh's n0 defaults — relay and address
//! lookup are the library's, not cluster configuration.

use anyhow::{Context, Result};
use iroh::endpoint::presets;

pub use iroh::endpoint::{Connection, RecvStream, SendStream};
pub use iroh::{Endpoint, EndpointAddr};

use crate::identity::{EndpointId, SecretKey};

/// Bind this identity's endpoint at `port` — 0 for an ephemeral socket
/// (palm's per-invocation dial), fixed where a firewall must name it.
/// Local peers resolve over mDNS where multicast exists; everything else
/// rides the n0 defaults.
pub async fn bind(identity: SecretKey, port: u16) -> Result<Endpoint> {
    let builder = || -> Result<_> {
        Endpoint::builder(presets::N0)
            .secret_key(identity.clone())
            .bind_addr((std::net::Ipv4Addr::UNSPECIFIED, port))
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
            builder()?.bind().await.context("binding the endpoint")
        }
    }
}

/// Dial `id` on `alpn`. The address is the id alone; lookup and the relay
/// do the finding.
pub async fn dial(endpoint: &Endpoint, id: EndpointId, alpn: &[u8]) -> Result<Connection> {
    endpoint
        .connect(id, alpn)
        .await
        .with_context(|| format!("dialing {} — is the peer on this network?", id.fmt_short()))
}
