//! build: what a cluster's declaration produces, which is NixOS closures and
//! the disk a machine with no log to read boots from. Every host of a system
//! boots the same generic system, one closure and one UKI naming its
//! toplevel, and a disk differs from its sibling only in the credential it
//! carries. The host's own configuration arrives by converging.
//!
//! The nix expressions ship embedded in the binary: nix receives a rendered
//! [`lock::Input`] and reads neither the lock nor the tree, and every
//! invocation goes out through [`proc::Command`].
//!
//! # Examples
//!
//! ```no_run
//! use build::{Build, Options, Category};
//! use identity::Name;
//! use lock::{Cluster, Lock};
//!
//! # async fn build(lock: &Lock, cluster: &Cluster, host: &Name) -> build::Result<()> {
//! let artifact = Category::new(lock, host)?
//!     .build(lock, cluster, host, &Options::default())
//!     .await?;
//! println!("{}", artifact.path().display());
//! # Ok(())
//! # }
//! ```

mod embedded;
mod error;
mod image;
mod nix;
mod nixos;

use std::future::Future;
use std::path::{Path, PathBuf};

use identity::Name;
use lock::{Cluster, Lock};

pub use embedded::Embedded;
pub use error::{Error, Result};
pub use image::{Image, Parts, Uki};
pub use nix::Options;
pub use nixos::{Closure, Nixos};

/// What a host is built into.
///
/// Each category composes its own kind of subject, and every one of them
/// answers with an [`Artifact`].
pub trait Build {
    /// Builds `host` of `cluster` as `lock` declares it, under `options`.
    fn build(
        &self,
        lock: &Lock,
        cluster: &Cluster,
        host: &Name,
        options: &Options,
    ) -> impl Future<Output = Result<Artifact>> + Send;
}

/// The host category a host is built through, read off the lock's own
/// declaration.
///
/// Every host a lock declares is a `[nixos.hosts]` entry, so every host of a
/// pass composes a closure and [`Category::Embedded`] is the reserved arm a
/// lock reaches once its grammar declares embedded hosts. A subject reaches its
/// category by construction rather than by a caller choosing one.
#[derive(Debug, Clone, Copy)]
pub enum Category {
    /// A host declared under `[nixos.hosts]`, built into a closure.
    Nixos,
    /// A host declared under `[embedded]`, which composes no closure.
    Embedded,
}

impl Category {
    /// Returns the category `lock` declares `host` under.
    ///
    /// A name the lock does not declare is refused as one: the grammar has no
    /// embedded category yet, so a typo'd or retired host would otherwise be
    /// refused as a kind of host the declaration cannot express.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] when the lock declares no such host.
    pub fn new(lock: &Lock, host: &Name) -> Result<Self> {
        if lock.hosts().contains_key(host) {
            return Ok(Category::Nixos);
        }
        Err(Error::declared(format!(
            "the lock declares no host `{host}`"
        )))
    }
}

impl Build for Category {
    async fn build(
        &self,
        lock: &Lock,
        cluster: &Cluster,
        host: &Name,
        options: &Options,
    ) -> Result<Artifact> {
        match self {
            Category::Nixos => Nixos.build(lock, cluster, host, options).await,
            Category::Embedded => Embedded.build(lock, cluster, host, options).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The category is the lock's declaration read back. A name it does not
    // declare is refused by that name, never as a category the grammar has no
    // table for.
    #[test]
    fn host_the_lock_does_not_declare_is_refused_by_name() {
        let cluster = fixture::cluster();
        let lock = fixture::lock(&cluster);
        let declared: Name = "dev-3".parse().unwrap();
        assert!(matches!(
            Category::new(&lock, &declared),
            Ok(Category::Nixos)
        ));

        let typo: Name = "dev-33".parse().unwrap();
        let err = Category::new(&lock, &typo).unwrap_err().to_string();
        assert!(err.contains("declares no host `dev-33`"), "{err}");
    }
}

/// A realised artifact: the store path nix produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    path: PathBuf,
}

impl Artifact {
    /// Returns the artifact nix realised at `path`.
    pub(crate) fn new(path: PathBuf) -> Self {
        Artifact { path }
    }

    /// Returns the store path nix realised.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
pub(crate) mod fixture {
    //! The lock crate's committed data repo, read as the workspace's authored
    //! ground truth: `dev` declares two hosts across both locations, every
    //! service the grammar names, and placements of both trees. Nothing here
    //! writes to it.

    use std::path::PathBuf;

    use lock::{Cluster, Lock};

    // Returns the `dev` cluster of the fixture repo.
    pub(crate) fn cluster() -> Cluster {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("the build crate sits in the workspace root")
            .join("lock/tests/fixture/clusters/dev");
        Cluster::open(&dir).expect("the fixture cluster opens")
    }

    // Returns its committed lock, through the one verification.
    pub(crate) fn lock(cluster: &Cluster) -> Lock {
        cluster.lock().expect("the fixture lock verifies")
    }
}
