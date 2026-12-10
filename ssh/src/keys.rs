//! [`ServerKeys`] and [`ClientKeys`]: the keys of a session between the operator and a host's
//! sshd.
//!
//! Each is a principal's ed25519 key, as every key derives from the one key: the host key is the
//! key of the component `ssh` on the host, and the user key the operator's, the locket's. The host
//! derives its host key from its own seed and knows the operator's public key as its locket's id;
//! the operator derives both from the locket's seed. None is generated or copied.

use std::fmt;

use identity::{Host, Id, Locket, Name, SecretKey, Seed};
use ssh_key::private::Ed25519Keypair;
use ssh_key::public::Ed25519PublicKey;
use ssh_key::{LineEnding, PrivateKey, PublicKey};
use zeroize::Zeroizing;

use crate::error::Result;

/// The name of the component whose key is a host's host key.
const SSH: Name = Name::from_static("ssh");

/// A host's sshd's keys: its host key, and the operator's public key it authorizes for every
/// user.
///
/// # Examples
///
/// ```no_run
/// use identity::{Root, Seed};
///
/// # fn run() -> Result<(), Box<dyn std::error::Error>> {
/// let locket = Seed::<Root>::generate().child(&"dev".parse()?);
/// let host = locket.child(&"dev-3".parse()?);
/// let keys = ssh::ServerKeys::new(&host, locket.id());
/// let server = ssh::Server::new("/var/lib/locket/ssh", &keys)?;
/// # Ok(())
/// # }
/// ```
pub struct ServerKeys {
    host: PrivateKey,
    operator: PublicKey,
}

impl ServerKeys {
    /// Returns the keys of the host of `seed`, of the locket whose id is `locket`.
    #[must_use]
    pub fn new(seed: &Seed<Host>, locket: Id<Locket>) -> ServerKeys {
        ServerKeys {
            host: private(&seed.component(&SSH).endpoint_key()),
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
    /// Writes the public halves alone.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerKeys")
            .field("host", self.host.public_key())
            .field("operator", &self.operator)
            .finish()
    }
}

/// The operator's keys to a host's sshd: its own key, which it authenticates with, and the host
/// key it accepts of the host alone.
pub struct ClientKeys {
    operator: PrivateKey,
    host: PublicKey,
}

impl ClientKeys {
    /// Returns the operator's keys of the locket of `seed` to its host `host`.
    #[must_use]
    pub fn new(seed: &Seed<Locket>, host: &Name) -> ClientKeys {
        let host = seed.child(host).component(&SSH).endpoint_key().public();
        ClientKeys {
            operator: private(&seed.endpoint_key()),
            host: PublicKey::from(Ed25519PublicKey(*host.as_bytes())),
        }
    }

    /// Returns the host key the operator accepts.
    pub(crate) fn host_key(&self) -> &PublicKey {
        &self.host
    }

    /// Returns the operator's key, which it authenticates with.
    pub(crate) fn operator_key(&self) -> &PrivateKey {
        &self.operator
    }
}

impl fmt::Debug for ClientKeys {
    /// Writes the public halves alone.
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

#[cfg(test)]
mod tests {
    use identity::Root;

    use super::*;

    // The host and the operator hold the two halves of each key: the host key the server writes
    // is the one the client accepts, and the key the server authorizes is the client's.
    #[test]
    fn the_server_and_the_client_hold_each_key_s_halves() {
        let locket = Seed::<Root>::generate().child(&"dev".parse().expect("a name"));
        let name: Name = "dev-3".parse().expect("a name");
        let server = ServerKeys::new(&locket.child(&name), locket.id());
        let client = ClientKeys::new(&locket, &name);
        let host = PrivateKey::from_openssh(&*server.host_private().expect("a key"))
            .expect("an OpenSSH private key");
        assert_eq!(host.public_key(), client.host_key());
        assert_eq!(
            client
                .operator_key()
                .public_key()
                .to_openssh()
                .expect("a line"),
            server.operator_public().expect("a line")
        );
    }
}
