//! [`Keys`], a host's SSH keys.

use std::fmt;

use identity::{Host, SecretKey, Seed};
use ssh_key::private::Ed25519Keypair;
use ssh_key::{LineEnding, PrivateKey};
use zeroize::Zeroizing;

use crate::error::Result;

/// The SSH keys of one host: the ed25519 host key its sshd presents and the ed25519 user key it
/// authorizes for every user.
///
/// Both derive from the host's seed ([`Seed::ssh_host_key`], [`Seed::ssh_user_key`]), so the
/// host and a client holding the root seed derive the same keys; none is generated or copied.
///
/// # Examples
///
/// ```
/// use identity::{Root, Seed};
///
/// let root = Seed::<Root>::generate();
/// let host = root.child(&"dev".parse()?).child(&"dev-3".parse()?);
/// let keys = ssh::Keys::from(&host);
/// let users = ["dyl".parse()?];
/// let server = ssh::Server::new(tempfile::tempdir()?.path().join("ssh"), &keys, &users)?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub struct Keys {
    host: PrivateKey,
    user: PrivateKey,
}

impl From<&Seed<Host>> for Keys {
    fn from(seed: &Seed<Host>) -> Self {
        Keys {
            host: openssh(&seed.ssh_host_key()),
            user: openssh(&seed.ssh_user_key()),
        }
    }
}

impl Keys {
    /// Returns the host key's public half, which a client accepts of the host alone.
    pub(crate) fn host_key(&self) -> &ssh_key::PublicKey {
        self.host.public_key()
    }

    /// Returns the user key, which a client authenticates with.
    pub(crate) fn user_key(&self) -> &PrivateKey {
        &self.user
    }

    /// Returns the host key's public half for `known_hosts`: `ssh-ed25519 <base64>`.
    pub(crate) fn host_public(&self) -> Result<String> {
        Ok(self.host.public_key().to_openssh()?)
    }

    /// Returns the host key in OpenSSH's private key format, unencrypted.
    pub(crate) fn host_private(&self) -> Result<Zeroizing<String>> {
        Ok(self.host.to_openssh(LineEnding::LF)?)
    }

    /// Returns the user key's public half as one line of `authorized_keys`.
    pub(crate) fn user_public(&self) -> Result<String> {
        Ok(self.user.public_key().to_openssh()?)
    }

    /// Returns the user key in OpenSSH's private key format, unencrypted.
    pub(crate) fn user_private(&self) -> Result<Zeroizing<String>> {
        Ok(self.user.to_openssh(LineEnding::LF)?)
    }
}

impl fmt::Debug for Keys {
    /// Writes the public halves alone.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Keys")
            .field("host", self.host.public_key())
            .field("user", self.user.public_key())
            .finish()
    }
}

/// Returns `key` as an OpenSSH ed25519 private key.
fn openssh(key: &SecretKey) -> PrivateKey {
    let seed = Zeroizing::new(key.to_bytes());
    PrivateKey::from(Ed25519Keypair::from_seed(&seed))
}

#[cfg(test)]
mod tests {
    use identity::Root;

    use super::*;

    fn host(name: &str) -> Seed<Host> {
        Seed::<Root>::generate()
            .child(&"dev".parse().expect("a name"))
            .child(&name.parse().expect("a name"))
    }

    // Each private key reads back in OpenSSH's format, with the public half each line states.
    #[test]
    fn private_keys_read_back_with_their_public_halves() {
        let keys = Keys::from(&host("dev-3"));
        let host_key = PrivateKey::from_openssh(&*keys.host_private().expect("a key"))
            .expect("an OpenSSH private key");
        assert_eq!(
            host_key.public_key().to_openssh().expect("a line"),
            keys.host_public().expect("a line")
        );
        let user_key = PrivateKey::from_openssh(&*keys.user_private().expect("a key"))
            .expect("an OpenSSH private key");
        assert_eq!(
            user_key.public_key().to_openssh().expect("a line"),
            keys.user_public().expect("a line")
        );
        assert_ne!(keys.host_public().ok(), keys.user_public().ok());
    }

    // One seed derives one set of keys, and the public key's 32 bytes are the derived key's.
    #[test]
    fn keys_are_a_function_of_the_seed() {
        let seed = host("dev-3");
        let (one, two) = (Keys::from(&seed), Keys::from(&seed));
        assert_eq!(one.host_public().ok(), two.host_public().ok());
        assert_eq!(
            *one.user_private().expect("a key"),
            *two.user_private().expect("a key")
        );
        let ed25519 = one
            .host
            .public_key()
            .key_data()
            .ed25519()
            .expect("an ed25519 key");
        assert_eq!(ed25519.as_ref(), seed.ssh_host_key().public().as_bytes());
    }
}
