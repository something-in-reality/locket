//! mesh: the 012 iroh mesh, from both edges — palm binds a throwaway endpoint
//! to dial a peer, the member daemon binds its own from the key it keeps.

use anyhow::{Context, Result};
use iroh::endpoint::presets;
use iroh::{Endpoint, EndpointAddr, EndpointId, SecretKey};

/// The dialable address of an endpoint: its id alone. n0's discovery resolves
/// the peer's home, so no relay guess rides the address.
pub fn addr(id: EndpointId) -> EndpointAddr {
    EndpointAddr::new(id)
}

/// Bind an endpoint under `secret`'s identity at `port` — 0 for an ephemeral
/// socket, the member's fixed one where the firewall must name it. The mesh
/// homes at n0's public set: publish and resolve through n0's discovery. No
/// protocol is accepted here; a caller that serves one mounts its own router.
/// mDNS falls back gracefully where multicast is unavailable (cloud hosts,
/// build sandboxes).
pub async fn endpoint(secret: SecretKey, port: u16) -> Result<Endpoint> {
    let builder = || -> Result<_> {
        Endpoint::builder(presets::N0)
            .secret_key(secret.clone())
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
            builder()?.bind().await.context("binding iroh endpoint")
        }
    }
}
