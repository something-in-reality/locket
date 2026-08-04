//! What a host's units spell — the agreement between the Nix that renders a
//! host (`belmont-nixos/nix`, `services/log/nix`) and the programs those units
//! start: three loopback sockets one program binds and another dials, and the
//! name systemd hands the boot credential under ([`crate::CREDENTIAL`]). The
//! one copy both sides read is `protocol/machine.json`; each module imports
//! it, and the pinning test below holds these constants to it.

/// Where the broker binds at the log's home: the address the daemon bridging
/// it dials (`belmont_log::LOCAL`) and the broker's own unit renders as
/// `IGGY_TCP_ADDRESS`.
pub const LOG: &str = "127.0.0.1:8012";

/// Where a host's binary cache binds (`object::cache::ADDR`) — the
/// substituter this host's nix reads cluster closures through, over loopback
/// HTTP, so a closure crosses the mesh as blobs and never as HTTP.
pub const CACHE: &str = "127.0.0.1:8090";

/// The daemon's QUIC socket (`belmont-nixos`' `PORT`), fixed so the firewall
/// can name it.
pub const MESH_PORT: u16 = 8012;

#[cfg(test)]
mod tests {
    use serde_json::json;

    /// The pin: `machine.json` is what the modules read, these constants are
    /// what the programs those modules start read, and the two are one
    /// agreement — an added key fails here too.
    #[test]
    fn the_constants_are_the_json_the_units_render() {
        let read: serde_json::Value =
            serde_json::from_str(include_str!("../machine.json")).unwrap();
        assert_eq!(
            read,
            json!({
                "cache": super::CACHE,
                "credential": crate::CREDENTIAL,
                "log": super::LOG,
                "mesh-port": super::MESH_PORT,
            })
        );
    }
}
