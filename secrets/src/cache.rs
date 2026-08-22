//! The pool's sealed-blob cache: one file per blob, named by its content
//! address. The filesystem is the whole of the state, with no index, no
//! manifest and no version, so a cache is whatever a directory holds and a
//! reboot needs nothing reconciled.

use std::path::{Path, PathBuf};

use protocol::Hash;

use crate::error::Result;
use crate::rewrap::Blob;

/// A directory of sealed blobs, addressed by content.
///
/// Entries hold sealed bytes only: a plaintext lives in tmpfs, and the cache
/// survives reboots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cache {
    dir: PathBuf,
}

impl Cache {
    /// Opens the cache at `dir`, creating it if it is absent.
    ///
    /// # Errors
    ///
    /// [`Error`](crate::Error::Io) when the directory cannot be made.
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self> {
        let dir = dir.into();
        fs_err::create_dir_all(&dir)?;
        Ok(Cache { dir })
    }

    /// Returns the directory the cache holds its entries in.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Returns the blob at `hash`, or `None` for a miss.
    ///
    /// An entry whose bytes no longer address it is a miss too: content
    /// addressing is the whole of the check, and a fetch replaces what it
    /// finds.
    ///
    /// # Errors
    ///
    /// [`Error`](crate::Error::Io) when the entry exists and does not read.
    pub fn get(&self, hash: Hash) -> Result<Option<Blob>> {
        let path = self.path(hash);
        let bytes = match fs_err::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let blob = Blob::from(bytes);
        Ok((blob.hash() == hash).then_some(blob))
    }

    /// Stores `blob` under its own address.
    ///
    /// The bytes are written to a temporary file in the same directory and
    /// renamed onto the entry, so a concurrent reader sees a whole blob or no
    /// blob.
    ///
    /// # Errors
    ///
    /// [`Error`](crate::Error::Io) when the blob cannot be staged, written or
    /// renamed onto its entry.
    pub fn insert(&self, blob: &Blob) -> Result<()> {
        let path = self.path(blob.hash());
        let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
        std::io::Write::write_all(&mut file, blob.as_bytes())?;
        file.persist(&path).map_err(std::io::Error::from)?;
        Ok(())
    }

    /// Returns where `hash` is held.
    fn path(&self, hash: Hash) -> PathBuf {
        self.dir.join(hash.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blob(bytes: &[u8]) -> Blob {
        Blob::from(bytes.to_vec())
    }

    #[test]
    fn cache_is_the_directory_it_holds() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path().join("secrets")).unwrap();
        let blob = blob(b"a sealed blob");
        assert!(cache.get(blob.hash()).unwrap().is_none());

        cache.insert(&blob).unwrap();
        assert_eq!(cache.get(blob.hash()).unwrap().unwrap(), blob);
        assert!(cache.get(self::blob(b"another").hash()).unwrap().is_none());

        let reopened = Cache::open(cache.dir()).unwrap();
        assert_eq!(reopened.get(blob.hash()).unwrap().unwrap(), blob);
    }

    #[test]
    fn insert_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path()).unwrap();
        let blob = blob(b"a sealed blob");
        cache.insert(&blob).unwrap();
        cache.insert(&blob).unwrap();
        assert_eq!(std::fs::read_dir(cache.dir()).unwrap().count(), 1);
    }

    #[test]
    fn damaged_entry_is_a_miss() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path()).unwrap();
        let blob = blob(b"a sealed blob");
        cache.insert(&blob).unwrap();
        std::fs::write(cache.dir().join(blob.hash().to_string()), b"damaged").unwrap();
        assert!(cache.get(blob.hash()).unwrap().is_none());

        cache.insert(&blob).unwrap();
        assert_eq!(cache.get(blob.hash()).unwrap().unwrap(), blob);
    }
}
