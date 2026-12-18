//! [`ClientKeys`]: the operator's keys for a session with a host's sshd.
//!
//! The user key is the operator's ed25519 key, which is the locket's key. The host key is the
//! P-256 key that the host's component `shell` derives for [`Purpose::SshHost`] from its seed. The
//! operator derives both from the locket's seed, so no key is generated or copied.

use std::fmt;

use identity::{Locket, Name, Purpose, SecretKey, Seed};
use ssh_key::private::Ed25519Keypair;
use ssh_key::public::{EcdsaPublicKey, KeyData};
use ssh_key::{PrivateKey, PublicKey};
use zeroize::Zeroizing;

/// The name of the component whose key for [`Purpose::SshHost`] is a host's host key.
pub(crate) const SHELL: Name = Name::from_static("shell");

/// The operator's keys for a host's sshd: the operator's own key, used to authenticate, and the
/// only host key it accepts from that host.
pub struct ClientKeys {
    operator: PrivateKey,
    host: PublicKey,
}

impl ClientKeys {
    /// Returns the operator's keys for the host `host` of the locket with seed `seed`.
    ///
    /// # Panics
    ///
    /// Never panics: a key derived for [`Purpose::SshHost`] is a scalar of P-256, and a P-256
    /// key is a NIST P-256 point.
    #[must_use]
    pub fn new(seed: &Seed<Locket>, host: &Name) -> ClientKeys {
        let scalar = seed.child(host).component(&SHELL).derive(Purpose::SshHost);
        let key = p256::ecdsa::SigningKey::from_slice(scalar.as_slice())
            .expect("a key derived for `ssh-host` is a scalar of P-256");
        let point = key.verifying_key().to_sec1_point(false);
        let host = EcdsaPublicKey::from_sec1_bytes(point.as_bytes())
            .expect("a P-256 key is a NIST P-256 point");
        ClientKeys {
            operator: private(&seed.endpoint_key()),
            host: PublicKey::from(KeyData::Ecdsa(host)),
        }
    }

    /// Returns the host key the operator accepts.
    pub(crate) fn host_key(&self) -> &PublicKey {
        &self.host
    }

    /// Returns the operator's key, used to authenticate.
    pub(crate) fn operator_key(&self) -> &PrivateKey {
        &self.operator
    }
}

impl fmt::Debug for ClientKeys {
    /// Writes only the public keys.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientKeys")
            .field("operator", self.operator.public_key())
            .field("host", &self.host)
            .finish()
    }
}

/// Returns `key` as an OpenSSH ed25519 private key.
fn private(key: &SecretKey) -> PrivateKey {
    let seed = Zeroizing::new(key.to_bytes());
    PrivateKey::from(Ed25519Keypair::from_seed(&seed))
}
