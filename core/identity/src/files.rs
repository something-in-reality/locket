//! [`FilesKey`]: the key that opens the sealed files of a locket's directory, which each host has.

use std::fmt;

use p256::pkcs8::{EncodePrivateKey as _, LineEnding};
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::level::{Host, Root};
use crate::sealed::Sealed;
use crate::seed::{Seed, scalar};

/// The key that seals the files of a locket's directory: the sealing key of the root seed, from which
/// neither the seed nor any other of its keys is computed.
///
/// The root seed makes it ([`Seed::files_key`]), and shares it with each host of the locket
/// ([`FilesKey::share`]). So a host opens a file that a declaration names, and seals one for a person,
/// without the root seed.
///
/// # Examples
///
/// ```
/// use identity::{FilesKey, Root, Seed};
///
/// let root = Seed::<Root>::generate();
/// let sealed = root.files_key().seal("users/alice/secrets/token.secret", b"hunter2");
///
/// let host = root.child(&"home".parse()?).child(&"server".parse()?);
/// let shared = root.files_key().share(&host);
/// let key = FilesKey::shared(&host, &shared)?;
/// assert_eq!(*key.open("users/alice/secrets/token.secret", &sealed)?, b"hunter2");
/// assert!(key.open("users/alice/secrets/other.secret", &sealed).is_err());
/// # Ok::<(), identity::Error>(())
/// ```
pub struct FilesKey(Zeroizing<[u8; 64]>);

/// What a host's share of the key is sealed with as associated data.
const SHARE: &[u8] = b"files key";

/// The context of the P-256 keys that are derived from the files' key by name.
const NAMED_KEY: &str = "locket 2026-12-23 named key of the files key";

impl fmt::Debug for FilesKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FilesKey").finish_non_exhaustive()
    }
}

impl Seed<Root> {
    /// Returns the key that seals the files of the directory of each of the root's lockets.
    #[must_use]
    pub fn files_key(&self) -> FilesKey {
        FilesKey(self.sealing_key())
    }
}

impl FilesKey {
    /// Returns `value` sealed as the file at `path` in the locket's directory, `/`-separated.
    #[must_use]
    pub fn seal(&self, path: &str, value: &[u8]) -> Sealed {
        Sealed::seal(&self.0, &[path.as_bytes()], value)
    }

    /// Returns the value of `sealed`, the file at `path` in the locket's directory.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Open`] if it was sealed under another key or for another path.
    pub fn open(&self, path: &str, sealed: &Sealed) -> Result<Zeroizing<Vec<u8>>> {
        sealed.open(&self.0, &[path.as_bytes()])
    }

    /// Returns the P-256 private key of `name`, as PKCS #8 in PEM: the same on every host.
    ///
    /// # Panics
    ///
    /// Never panics: a P-256 key encodes as PKCS #8.
    #[must_use]
    pub fn private_key(&self, name: &str) -> Zeroizing<String> {
        let key = scalar(NAMED_KEY, &[self.0.as_slice(), name.as_bytes()]);
        (key.to_pkcs8_pem(LineEnding::LF)).expect("a P-256 key encodes as PKCS #8")
    }

    /// Returns the key sealed to `host`.
    #[must_use]
    pub fn share(&self, host: &Seed<Host>) -> Sealed {
        host.seal(&[SHARE], self.0.as_slice())
    }

    /// Returns the key that [`FilesKey::share`] sealed to `host`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Open`] if `sealed` is not a share of the host's.
    pub fn shared(host: &Seed<Host>, sealed: &Sealed) -> Result<FilesKey> {
        let opened = host.open(&[SHARE], sealed)?;
        let key = <[u8; 64]>::try_from(opened.as_slice()).map_err(|_| Error::Open)?;
        Ok(FilesKey(Zeroizing::new(key)))
    }
}

#[cfg(test)]
mod tests {
    use crate::fixture;

    // A person's sealed files outlive every version of locket.
    #[test]
    fn a_file_that_the_root_seed_sealed_opens_under_the_files_key() {
        let root = fixture::known_root();
        let path = "users/alice/secrets/token.secret";
        let sealed = root.seal(&[path.as_bytes()], b"hunter2");
        let opened = root.files_key().open(path, &sealed).expect("it opens");
        assert_eq!(*opened, b"hunter2");
        assert_eq!(root.files_key().seal(path, b"hunter2"), sealed);
    }
}
