//! [`Tree`]: a directory in the store, pinned by its NAR hash.

use std::path::Path;

use crate::error::{Error, Result};
use crate::flake_ref::FlakeRef;
use crate::nar_hash::NarHash;
use crate::store_path::StorePath;

/// A tree in the store and the NAR hash that pins it, as `fetchTree` locks a `path` input.
///
/// [`FlakeRef::from`] gives the reference pure evaluation reads it under.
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

    /// Adds the directory `dir` to the store, named `source`, with one `nix flake prefetch` of
    /// `path:<dir>`, and returns it with its NAR hash.
    ///
    /// The directory is canonicalised first, since a `path` reference refuses a path through a
    /// symbolic link. The store path is the one nix's own fetch of the same tree gives.
    ///
    /// # Errors
    ///
    /// [`Error::Path`] when `dir` fails to resolve, [`Error::Io`] and [`Error::Exit`] when nix
    /// fails, and [`Error::Json`] when it answers in another shape.
    pub async fn add(dir: &Path) -> Result<Tree> {
        let canonical = tokio::fs::canonicalize(dir)
            .await
            .map_err(|source| Error::Path {
                path: dir.to_owned(),
                source,
            })?;
        let prefetched = FlakeRef::from(format!("path:{}", canonical.display()))
            .prefetch()
            .await?;
        Ok(prefetched.tree)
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
