//! [`Tree`]: a directory in the store, pinned by its NAR hash.

use crate::daemon::Daemon;
use crate::error::{Error, Result};
use crate::file_system_object::FileSystemObject;
use crate::nar_hash::NarHash;
use crate::store_path::StorePath;

/// The name a tree takes in the store, as nix's fetchers name what they fetch.
const NAME: &str = "source";

/// A tree in the store and the NAR hash that pins it, as `fetchTree` locks a `path` input.
///
/// [`FlakeRef::from`](crate::FlakeRef::from) gives the reference pure evaluation reads it under.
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

    /// Adds `tree` to the store through `daemon`, named `source` and addressed by the SHA-256 hash
    /// of its NAR, and returns it with that hash.
    ///
    /// The store path is the one nix's own fetch of the same tree gives.
    ///
    /// # Errors
    ///
    /// [`Error::Daemon`](crate::Error::Daemon), [`Error::Protocol`](crate::Error::Protocol) and
    /// [`Error::Refused`](crate::Error::Refused) when the daemon fails to add it.
    pub async fn add(daemon: &mut Daemon, tree: &FileSystemObject) -> Result<Tree> {
        let path_info = daemon.add_to_store(NAME, &tree.to_nar()).await?;
        Ok(Tree::new(path_info.store_path, path_info.nar_hash))
    }

    /// Returns the tree the store holds at `store_path`, pinned by the NAR hash the store records
    /// of it, through `daemon`.
    ///
    /// # Errors
    ///
    /// [`Error::Absent`] when the store lacks the path, and [`Error::Daemon`],
    /// [`Error::Protocol`] and [`Error::Refused`] when the daemon fails to answer.
    pub async fn query(daemon: &mut Daemon, store_path: &StorePath) -> Result<Tree> {
        let path_info = daemon
            .query_path_info(store_path)
            .await?
            .ok_or_else(|| Error::Absent {
                store_path: store_path.clone(),
            })?;
        Ok(Tree::new(path_info.store_path, path_info.nar_hash))
    }

    /// Returns where the tree is.
    #[must_use]
    pub fn store_path(&self) -> &StorePath {
        &self.store_path
    }

    /// Returns the NAR hash of its contents.
    #[must_use]
    pub fn nar_hash(&self) -> &NarHash {
        &self.nar_hash
    }
}
