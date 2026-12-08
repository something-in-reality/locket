//! [`PathInfo`], what the store records of a path.

use std::collections::BTreeSet;

use locket::Blob;
use locket::nix::StorePath;

/// A store path and the part of its store record that a copy of it carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathInfo {
    /// The path: `/nix/store/<digest>-<name>`.
    pub path: String,
    /// The derivation that built it.
    pub deriver: Option<String>,
    /// The SHA-256 of its NAR.
    pub nar_hash: [u8; 32],
    /// The length of its NAR, in bytes.
    pub nar_size: u64,
    /// The paths it refers to, itself included where it refers to itself.
    pub references: BTreeSet<String>,
    /// Its content address, where it has one: `text:sha256:…`, `fixed:r:sha256:…`.
    pub content_address: Option<String>,
}

impl PathInfo {
    /// Returns the path as locket names it, with `nar`, the blob of its NAR.
    pub fn into_store_path(self, nar: Blob) -> StorePath {
        StorePath {
            path: self.path,
            nar,
            nar_hash: self.nar_hash,
            references: self.references.into_iter().collect(),
            deriver: self.deriver,
            content_address: self.content_address,
        }
    }
}

impl From<&StorePath> for PathInfo {
    /// Returns what the store records of `path`, its NAR's length the blob's.
    fn from(path: &StorePath) -> PathInfo {
        PathInfo {
            path: path.path.clone(),
            deriver: path.deriver.clone(),
            nar_hash: path.nar_hash,
            nar_size: path.nar.size,
            references: path.references.iter().cloned().collect(),
            content_address: path.content_address.clone(),
        }
    }
}
