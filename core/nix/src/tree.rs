//! [`Tree`], a directory in the store pinned by its NAR hash.

use crate::daemon::Daemon;
use crate::error::Result;
use crate::file_system_object::FileSystemObject;
use crate::nar_hash::NarHash;
use crate::store_path::StorePath;

/// A tree's name in the store, as nix's fetchers name what they fetch.
const NAME: &str = "source";

/// A tree in the store and the NAR hash that pins it, as `fetchTree` locks a `path` input.
///
/// [`FlakeRef::from`](crate::FlakeRef::from) gives the reference pure evaluation reads it by.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Tree {
    store_path: StorePath,
    nar_hash: NarHash,
}

impl Tree {
    /// Returns the tree at `store_path`, pinned by `nar_hash`.
    pub(crate) fn new(store_path: StorePath, nar_hash: NarHash) -> Self {
        Tree {
            store_path,
            nar_hash,
        }
    }

    /// Adds `tree` to `daemon`'s store, named `source` and content-addressed by its NAR's
    /// SHA-256.
    ///
    /// The store path is the one nix's own fetch of the same tree gives.
    ///
    /// # Errors
    ///
    /// The errors of every [`Daemon`] operation.
    pub async fn add(daemon: &mut Daemon, tree: &FileSystemObject) -> Result<Tree> {
        let path_info = daemon.add_to_store(NAME, &tree.to_nar()).await?;
        Ok(Tree::new(path_info.store_path, path_info.nar_hash))
    }

    /// Returns the tree's store path.
    #[must_use]
    pub fn store_path(&self) -> &StorePath {
        &self.store_path
    }

    /// Returns the tree's NAR hash.
    #[must_use]
    pub fn nar_hash(&self) -> &NarHash {
        &self.nar_hash
    }
}
