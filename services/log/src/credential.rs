//! Who may speak to the broker, and with what. One family under `host_root`
//! (`mesh::identity`), rendered here as the strings iggy authenticates with,
//! so the three sides of the log agree by derivation rather than by a file
//! anyone had to copy:
//!
//! - the **broker's root** is a leaf of the *log host's* root. The log host
//!   renders it into the broker's environment at boot; the seed-holder
//!   re-derives it to dial as root. Nobody else can compute it.
//! - a **member's own** credential is a leaf of *its own* root, under a
//!   username naming the host. A member derives it from its credential at
//!   every dial and writes it nowhere.
//!
//! The broker cannot compute a member's credential — the two share no root
//! — so the seed-holder, who derives both, is what provisions members
//! ([`crate::Log::ensure_member`], run by `palm release`). That is the whole
//! of the asymmetry, and it is why the log has no shared password to place.

use mesh::identity;
use protocol::HostRoot;
use zeroize::Zeroizing;

/// The broker's root principal. iggy's own name for it, kept: the broker is
/// the vendor's, and this is the account it starts with.
pub const ROOT_USER: &str = "iggy";

/// Members' usernames carry the plane's prefix, so a host can never be named
/// into a collision with the broker's own root account.
const MEMBER_PREFIX: &str = "belmont-";

/// The broker's root credential, from the log host's root. Hex, so it
/// survives an environment file, a connection string and a mesh frame
/// unchanged.
pub fn root(log_host: &HostRoot) -> Zeroizing<String> {
    Zeroizing::new(hex::encode(identity::log_root_key(log_host).as_slice()))
}

/// A member's own broker credential, from its own root.
pub fn member(host: &HostRoot) -> Zeroizing<String> {
    Zeroizing::new(hex::encode(identity::log_member_key(host).as_slice()))
}

/// A member's broker username: its host name under the plane's prefix.
pub fn user(host: &str) -> String {
    format!("{MEMBER_PREFIX}{host}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root_of(n: u8) -> HostRoot {
        HostRoot::new([n; 32])
    }

    /// The asymmetry stated as a test: the two sides of the log derive
    /// different secrets from different roots, and neither can compute the
    /// other's — which is what the seed-holder's provisioning is for.
    #[test]
    fn the_broker_and_a_member_hold_different_secrets() {
        assert_ne!(*root(&root_of(7)), *member(&root_of(7)));
        assert_ne!(*member(&root_of(7)), *member(&root_of(8)));
        assert_eq!(*root(&root_of(7)), *root(&root_of(7)));
    }

    /// A credential survives any transport it crosses: hex, so a connection
    /// string, an environment file and a mesh frame carry the same bytes.
    #[test]
    fn a_credential_is_hex() {
        let credential = root(&root_of(7));
        assert_eq!(credential.len(), 64);
        assert!(credential.chars().all(|c| c.is_ascii_hexdigit()));
    }

    /// A member is never the broker's root, whatever the host is called.
    #[test]
    fn a_member_is_never_the_root_account() {
        assert_eq!(user("dev-3"), "belmont-dev-3");
        assert_ne!(user(ROOT_USER), ROOT_USER);
    }
}
