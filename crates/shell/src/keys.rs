//! [`ServerKeys`] and [`ClientKeys`]: the keys of a session between the operator and a host's
//! sshd.
//!
//! Each is a principal's ed25519 key, since every key is derived from the root key. The host key
//! is the key of the component `shell` on the host, and the user key is the operator's key, which is
//! the locket's key. The host derives its host key from its own seed and knows the operator's
//! public key as its locket's id. The operator derives both from the locket's seed. No key is
//! generated or copied.

use std::fmt;

use identity::{Host, Id, Locket, Name, SecretKey, Seed};
use ssh_key::private::Ed25519Keypair;
use ssh_key::public::Ed25519PublicKey;
use ssh_key::{LineEnding, PrivateKey, PublicKey};
use zeroize::Zeroizing;

use crate::error::Result;

/// The name of the component whose key is used as a host's host key.
const SHELL: Name = Name::from_static("shell");

/// The keys of a host's sshd: the host key, and the operator's public key that sshd authorizes
/// for every user.
///
/// # Examples
///
/// ```no_run
/// use identity::{Root, Seed};
///
/// # fn run() -> Result<(), Box<dyn std::error::Error>> {
/// let locket = Seed::<Root>::generate().child(&"dev".parse()?);
/// let host = locket.child(&"dev-3".parse()?);
/// let keys = shell::ServerKeys::new(&host, locket.id());
/// let server = shell::Server::new("/var/lib/locket/shell", &keys)?;
/// # Ok(())
/// # }
/// ```
pub struct ServerKeys {
    host: PrivateKey,
    operator: PublicKey,
}

impl ServerKeys {
    /// Returns the keys of the host with seed `seed`, in the locket whose id is `locket`.
    #[must_use]
    pub fn new(seed: &Seed<Host>, locket: Id<Locket>) -> ServerKeys {
        ServerKeys {
            host: private(&seed.component(&SHELL).endpoint_key()),
            operator: PublicKey::from(Ed25519PublicKey(*locket.as_bytes())),
        }
    }

    /// Returns the host key in OpenSSH's private key format, unencrypted.
    pub(crate) fn host_private(&self) -> Result<Zeroizing<String>> {
        Ok(self.host.to_openssh(LineEnding::LF)?)
    }

    /// Returns the operator's public key as one line of `authorized_keys`.
    pub(crate) fn operator_public(&self) -> Result<String> {
        Ok(self.operator.to_openssh()?)
    }
}

impl fmt::Debug for ServerKeys {
    /// Writes only the public keys.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerKeys")
            .field("host", self.host.public_key())
            .field("operator", &self.operator)
            .finish()
    }
}

/// The operator's keys for a host's sshd: the operator's own key, used to authenticate, and the
/// only host key it accepts from that host.
pub struct ClientKeys {
    operator: PrivateKey,
    host: PublicKey,
}

impl ClientKeys {
    /// Returns the operator's keys for the host `host` of the locket with seed `seed`.
    #[must_use]
    pub fn new(seed: &Seed<Locket>, host: &Name) -> ClientKeys {
        let host = seed.child(host).component(&SHELL).endpoint_key().public();
        ClientKeys {
            operator: private(&seed.endpoint_key()),
            host: PublicKey::from(Ed25519PublicKey(*host.as_bytes())),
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
