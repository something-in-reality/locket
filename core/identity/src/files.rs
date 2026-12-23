use std::fmt;

use p256::pkcs8::{EncodePrivateKey as _, LineEnding};
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::level::{Host, Root};
use crate::sealed::Sealed;
use crate::seed::{Seed, scalar};

/// The key that seals the files of a locket's directory. Neither the root seed nor any other of its
/// keys is computed from it.
pub struct FilesKey(Zeroizing<[u8; 64]>);

const SHARE: &[u8] = b"files key";

const NAMED_KEY: &str = "locket 2026-12-23 named key of the files key";

impl fmt::Debug for FilesKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FilesKey").finish_non_exhaustive()
    }
}

impl Seed<Root> {
    /// Returns the key of the files of each of the root's lockets.
    #[must_use]
    pub fn files_key(&self) -> FilesKey {
        FilesKey(self.sealing_key())
    }
}

impl FilesKey {
    /// Returns `value` sealed as the file at `path` in the locket's directory.
    #[must_use]
    pub fn seal(&self, path: &str, value: &[u8]) -> Sealed {
        Sealed::seal(&self.0, &[path.as_bytes()], value)
    }

    /// Returns the value of the file at `path` in the locket's directory.
    pub fn open(&self, path: &str, sealed: &Sealed) -> Result<Zeroizing<Vec<u8>>> {
        sealed.open(&self.0, &[path.as_bytes()])
    }

    /// Returns the P-256 key of `name`, as PKCS #8 in PEM: the same on every host.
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
    pub fn shared(host: &Seed<Host>, sealed: &Sealed) -> Result<FilesKey> {
        let opened = host.open(&[SHARE], sealed)?;
        let key = <[u8; 64]>::try_from(opened.as_slice()).map_err(|_| Error::Open)?;
        Ok(FilesKey(Zeroizing::new(key)))
    }
}
