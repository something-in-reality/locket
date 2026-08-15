//! build — what a cluster's declaration produces: NixOS closures, and the
//! disk a machine with no log to read boots from. Every host of a system
//! double boots the same generic system — one closure, one UKI naming its
//! toplevel — and a disk differs from its sibling only in the credential it
//! carries. The host's own configuration arrives by converging.
//!
//! The nix expressions ship embedded in the binary: nix receives a rendered
//! [`lock::Spec`] and the cluster's topology and reads neither the lock nor
//! the tree, and every invocation goes out through [`proc::Command`].

mod embedded;
mod image;
mod nix;
mod nixos;

use std::future::Future;
use std::path::{Path, PathBuf};

use anyhow::Result;
use identity::Name;
use lock::{Cluster, Lock};

pub use embedded::Embedded;
pub use image::{Image, Parts, Uki};
pub use nixos::{Closure, Nixos};

/// What a host is built into. Each register composes its own kind of subject,
/// and every one of them answers with an [`Artifact`].
pub trait Build {
    /// Build `host` of `cluster` as `lock` declares it.
    fn build(
        &self,
        lock: &Lock,
        cluster: &Cluster,
        host: &Name,
    ) -> impl Future<Output = Result<Artifact>> + Send;
}

/// A realised artifact: the store path nix produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    path: PathBuf,
}

impl Artifact {
    /// The artifact nix realised at `path`.
    pub(crate) fn realised(path: PathBuf) -> Self {
        Artifact { path }
    }

    /// Where the artifact is in the store.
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

    /// The `dev` cluster of the fixture repo.
    pub(crate) fn cluster() -> Cluster {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("the build crate sits in the workspace root")
            .join("lock/tests/fixture/clusters/dev");
        Cluster::open(&dir).expect("the fixture cluster opens")
    }

    /// Its committed lock, through the one verification.
    pub(crate) fn lock(cluster: &Cluster) -> Lock {
        cluster.lock().expect("the fixture lock verifies")
    }
}
