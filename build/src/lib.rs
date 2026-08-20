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

use anyhow::{Result, bail};
use identity::Name;
use lock::{Cluster, Lock};

pub use embedded::Embedded;
pub use image::{Image, Parts, Uki};
pub use nix::Options;
pub use nixos::{Closure, Nixos};

/// What a host is built into. Each register composes its own kind of subject,
/// and every one of them answers with an [`Artifact`].
pub trait Build {
    /// Build `host` of `cluster` as `lock` declares it, under `options`.
    fn build(
        &self,
        lock: &Lock,
        cluster: &Cluster,
        host: &Name,
        options: &Options,
    ) -> impl Future<Output = Result<Artifact>> + Send;
}

/// The register a host is built through, read off the lock's own
/// declaration. Every host a lock declares is a `[nixos.hosts]` entry, so
/// every host of a pass composes a closure and [`Register::Embedded`] is the
/// reserved arm a lock reaches once its grammar declares embedded hosts —
/// which is how a subject reaches its register by construction rather than by
/// a caller choosing one.
#[derive(Debug, Clone, Copy)]
pub enum Register {
    Nixos,
    Embedded,
}

impl Register {
    /// The register `lock` declares `host` under.
    ///
    /// A name the lock does not declare is refused as one: the grammar has no
    /// embedded register yet, so a typo'd or retired host would otherwise be
    /// refused as a kind of host the declaration cannot express.
    pub fn of(lock: &Lock, host: &Name) -> Result<Self> {
        if lock.hosts().contains_key(host) {
            return Ok(Register::Nixos);
        }
        bail!(
            "the lock declares no host `{host}` — name a host the lock holds, or declare \
             `{host}` in cluster.toml and re-author the lock, then re-run"
        )
    }
}

impl Build for Register {
    async fn build(
        &self,
        lock: &Lock,
        cluster: &Cluster,
        host: &Name,
        options: &Options,
    ) -> Result<Artifact> {
        match self {
            Register::Nixos => Nixos.build(lock, cluster, host, options).await,
            Register::Embedded => Embedded.build(lock, cluster, host, options).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The register is the lock's declaration read back, and a name it does
    /// not declare is refused by that name — never as a register the grammar
    /// has no table for.
    #[test]
    fn a_host_the_lock_does_not_declare_is_refused_by_name() {
        let cluster = fixture::cluster();
        let lock = fixture::lock(&cluster);
        let declared: Name = "dev-3".parse().unwrap();
        assert!(matches!(
            Register::of(&lock, &declared),
            Ok(Register::Nixos)
        ));

        let typo: Name = "dev-33".parse().unwrap();
        let err = Register::of(&lock, &typo).unwrap_err().to_string();
        assert!(err.contains("declares no host `dev-33`"), "{err}");
        assert!(err.contains("cluster.toml"), "{err}");
    }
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
