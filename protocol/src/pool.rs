//! The pool's contents, by name — the agreement between the Nix that builds
//! a genesis pool (`palm/nix/genesis.nix`) and the daemon that converges from it
//! (`belmont-nixos`). The one copy both sides read is `protocol/pool.json`:
//! compose imports it, and the pinning test below holds these constants to
//! it, so drift is a failing test rather than a machine that never switches.
//!
//! A genesis pool carries three things beyond the layout's directories: the
//! closure's store paths under `nix/store`, the registration that makes them
//! valid to nix, and a symlink naming the toplevel to switch into. A pool
//! that converges from the log carries none of them — the daemon decides
//! which kind it is standing on by looking for the symlink.

/// Where the layout's `pool` partition is mounted — the root every name
/// below is relative to.
pub const MOUNT: &str = "/pool";

/// `nix-store --load-db` material for the shipped closure, at the pool
/// root. The spelling is `make-ext4-fs.nix`'s own, kept rather than coined.
pub const REGISTRATION: &str = "nix-path-registration";

/// The genesis pointer: a symlink at the pool root naming the shipped
/// closure's toplevel. Present exactly when the pool carries a closure.
pub const TOPLEVEL: &str = "genesis";

#[cfg(test)]
mod tests {
    use serde_json::json;

    /// The pin: `pool.json` is what Nix reads, these constants are what the
    /// daemon reads, and the two are one agreement.
    #[test]
    fn the_constants_are_the_json_nix_reads() {
        let read: serde_json::Value = serde_json::from_str(include_str!("../pool.json")).unwrap();
        assert_eq!(
            read,
            json!({
                "mount": super::MOUNT,
                "registration": super::REGISTRATION,
                "toplevel": super::TOPLEVEL,
            })
        );
    }
}
