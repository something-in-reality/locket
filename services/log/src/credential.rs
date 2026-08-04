//! Who may connect to the broker, and with what: two leaves of the same family
//! under `host_root` (`mesh::identity`), rendered here as the strings iggy
//! authenticates with. The broker's root account derives from the *log
//! host's* root; each host's own account derives from *its own* root, under a
//! username naming the host. The two share no root, so the seed owner — who
//! derives both — is what provisions hosts ([`crate::Log::ensure_host`], run
//! by `palm release`), and the log has no shared password to place.

use mesh::identity;
use protocol::HostRoot;
use zeroize::Zeroizing;

/// The broker's root principal. iggy's own name for it, kept: the broker is
/// the vendor's, and this is the account it starts with.
pub const ROOT_USER: &str = "iggy";

/// Host usernames carry the platform's prefix, so a host can never be named
/// into a collision with the broker's own root account.
const HOST_PREFIX: &str = "belmont-";

/// The broker's root credential, from the log host's root. Hex, so it
/// survives an environment file, a connection string and a mesh frame
/// unchanged.
pub fn root(log_host: &HostRoot) -> Zeroizing<String> {
    Zeroizing::new(hex::encode(identity::log_root_key(log_host).as_slice()))
}

/// A host's own broker credential, from its own root.
pub fn host(host_root: &HostRoot) -> Zeroizing<String> {
    Zeroizing::new(hex::encode(identity::log_host_key(host_root).as_slice()))
}

/// A host's broker username: its host name under the platform's prefix.
pub fn user(host: &str) -> String {
    format!("{HOST_PREFIX}{host}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root_of(n: u8) -> HostRoot {
        HostRoot::new([n; 32])
    }

    /// The asymmetry stated as a test: the two sides of the log derive
    /// different secrets from different roots, and neither can compute the
    /// other's — which is what the seed owner's provisioning is for.
    #[test]
    fn the_broker_and_a_host_hold_different_secrets() {
        assert_ne!(*root(&root_of(7)), *host(&root_of(7)));
        assert_ne!(*host(&root_of(7)), *host(&root_of(8)));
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

    /// A host is never the broker's root, whatever the host is called.
    #[test]
    fn a_host_is_never_the_root_account() {
        assert_eq!(user("dev-3"), "belmont-dev-3");
        assert_ne!(user(ROOT_USER), ROOT_USER);
    }
}
