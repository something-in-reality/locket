//! The daemon's edge onto the 012 mesh: the key this host binds with, over
//! palm's endpoint.

pub use iroh::{Endpoint, EndpointAddr, SecretKey};
pub use palm::mesh::endpoint;

/// The member's QUIC socket — fixed so the firewall can name it; the cluster
/// module opens exactly this and mDNS.
pub const PORT: u16 = 8012;
