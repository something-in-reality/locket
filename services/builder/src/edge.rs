//! The pass's edge: everything it touches that is not the log — the data
//! repo it watches, the revisions it resolves, the closures nix realises and
//! the bytes they become. [`Nix`] is the service's; the crate's tests stand
//! their own across it, so the loop runs with no network and no nix.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use build::{Build, Options, Register};
use futures_util::future::BoxFuture;
use identity::Name;
use lock::{Cluster, Lock, Remote, Rev};
use object::ingest::Pins;
use proc::Item;
use protocol::PathInfo;
use tokio::sync::mpsc::Sender;
use tokio::task::block_in_place;
use tracing::trace;

/// One revision, resolved: the revision itself, the cluster its tree declares
/// and the lock that tree verifies to.
///
/// Every host of a pass is derived from these three.
pub(crate) struct Resolved {
    pub(crate) rev: Rev,
    pub(crate) cluster: Cluster,
    pub(crate) lock: Lock,
}

/// Why a revision did not resolve.
///
/// The two halves are paced differently. A fetch reaches the network, nix and
/// a store write, so a failure there says nothing about the declaration and
/// the next tick fetches again. A declaration that names no such cluster, or
/// whose lock does not verify, is broken until the repo moves.
#[derive(Debug)]
pub(crate) enum Unresolved {
    /// The revision's tree was not fetched.
    Fetch(anyhow::Error),
    /// The revision's declaration does not answer for this cluster.
    Declaration(anyhow::Error),
}

/// What a build realised: the store path nix printed, and the root holding
/// it until the blobs that carry it are rooted.
pub(crate) struct Realised {
    pub(crate) path: PathBuf,
    pub(crate) root: Root,
}

/// The edge itself.
pub(crate) trait Edge: Send + Sync {
    /// Returns the tip of the data repo's default branch — the sensor a pass
    /// reads main with.
    fn head(&self) -> BoxFuture<'_, Result<Rev>>;

    /// Returns this builder's cluster at `rev`, opened over the fetched tree
    /// and verified.
    fn resolve<'a>(&'a self, rev: &'a Rev) -> BoxFuture<'a, Result<Resolved, Unresolved>>;

    /// Builds `host`'s closure, sending every item nix produces to `items` as
    /// it arrives.
    fn build<'a>(
        &'a self,
        at: &'a Resolved,
        host: &'a Name,
        items: Sender<Item>,
    ) -> BoxFuture<'a, Result<Realised>>;

    /// Ingests `toplevel`'s closure into the store this host serves, pinned
    /// in `pins`, and returns the facts it produced.
    fn ingest<'a>(
        &'a self,
        pins: &'a mut Pins,
        toplevel: &'a Path,
    ) -> BoxFuture<'a, Result<Vec<PathInfo>>>;

    /// Releases the out-links of hosts `lock` does not declare.
    ///
    /// A link is a gc root, so one left behind by a host dropped from the lock
    /// holds its last generation in the store forever.
    fn sweep(&self, lock: &Lock) -> Result<()>;
}

/// A gc root over a built path: nix links what it realises here, so its own
/// collector cannot take it while the pass is still ingesting.
///
/// Dropping the root removes the link, which is how it is released once the
/// blobs hold the bytes. The default is the root of a build that linked
/// nothing.
#[derive(Default)]
pub(crate) struct Root(Option<PathBuf>);

impl Root {
    /// Returns the root a build's out-link is.
    fn held(link: PathBuf) -> Self {
        Root(Some(link))
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        if let Some(link) = &self.0 {
            // A build that failed leaves no link, which is the ordinary
            // release of a root that was never taken.
            if let Err(e) = std::fs::remove_file(link) {
                trace!(link = %link.display(), error = %e, "the build root is already released");
            }
        }
    }
}

/// The service's edge: gix lists the remote's refs, nix fetches a revision
/// and realises a closure, and the store this host serves takes the bytes.
pub(crate) struct Nix {
    /// The cluster this builder serves — its credential's, and the one
    /// cluster of the data repo it reads.
    cluster: Name,
    remote: Remote,
    store: object::Store,
    /// Where a build's out-links live.
    roots: PathBuf,
    jobs: u32,
    cores: u32,
}

impl Nix {
    /// Returns the edge that serves `cluster` out of `remote`, building into
    /// `store` and linking under `roots`.
    pub(crate) fn new(
        cluster: Name,
        remote: Remote,
        store: object::Store,
        roots: PathBuf,
        jobs: u32,
        cores: u32,
    ) -> Self {
        Nix {
            cluster,
            remote,
            store,
            roots,
            jobs,
            cores,
        }
    }
}

impl Edge for Nix {
    fn head(&self) -> BoxFuture<'_, Result<Rev>> {
        // The listing blocks: `block_in_place` hands this worker's other
        // tasks to the runtime for the duration.
        Box::pin(async move { block_in_place(|| self.remote.head()) })
    }

    fn resolve<'a>(&'a self, rev: &'a Rev) -> BoxFuture<'a, Result<Resolved, Unresolved>> {
        // The fetch runs nix and the verification walks the tree; both block,
        // so both are announced to the runtime.
        Box::pin(async move {
            block_in_place(|| {
                let clusters = self.remote.fetch(rev).map_err(Unresolved::Fetch)?;
                let cluster = clusters
                    .into_iter()
                    .find(|cluster| cluster.name() == &self.cluster)
                    .with_context(|| {
                        format!("expected a cluster `{}` at {rev}, found none", self.cluster)
                    })
                    .map_err(Unresolved::Declaration)?;
                let lock = cluster.read_lock().map_err(Unresolved::Declaration)?;
                Ok(Resolved {
                    rev: rev.clone(),
                    cluster,
                    lock,
                })
            })
        })
    }

    fn build<'a>(
        &'a self,
        at: &'a Resolved,
        host: &'a Name,
        items: Sender<Item>,
    ) -> BoxFuture<'a, Result<Realised>> {
        Box::pin(async move {
            std::fs::create_dir_all(&self.roots)
                .with_context(|| format!("making the build roots at {}", self.roots.display()))?;
            let (link, options) =
                options(&self.roots, host, &at.lock, self.jobs, self.cores, items);
            // Taken before the build so a build that fails part way releases
            // whatever nix did link.
            let root = Root::held(link);
            let artifact = Register::new(&at.lock, host)?
                .build(&at.lock, &at.cluster, host, &options)
                .await?;
            Ok(Realised {
                path: artifact.path().to_owned(),
                root,
            })
        })
    }

    fn ingest<'a>(
        &'a self,
        pins: &'a mut Pins,
        toplevel: &'a Path,
    ) -> BoxFuture<'a, Result<Vec<PathInfo>>> {
        Box::pin(async move { object::ingest::closure(&self.store, pins, toplevel).await })
    }

    fn sweep(&self, lock: &Lock) -> Result<()> {
        sweep(&self.roots, lock)
    }
}

/// Returns one host's build: the out-link nix writes its result to, and the
/// options that name it.
///
/// Both come from the one join, so the root this pass holds and the link nix
/// writes cannot drift.
fn options(
    roots: &Path,
    host: &Name,
    lock: &Lock,
    jobs: u32,
    cores: u32,
    items: Sender<Item>,
) -> (PathBuf, Options) {
    let link = roots.join(host.as_str());
    let options = Options::default()
        .jobs(jobs)
        .cores(cores)
        .root(link.clone())
        .belmont(&lock.belmont().rev)
        .items(items);
    (link, options)
}

/// Removes every out-link under `roots` naming a host `lock` does not
/// declare.
///
/// A directory that does not exist yet holds no roots; the first build makes
/// it.
fn sweep(roots: &Path, lock: &Lock) -> Result<()> {
    let entries = match std::fs::read_dir(roots) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(e)
                .with_context(|| format!("reading the build roots at {}", roots.display()));
        }
    };
    for entry in entries {
        let entry =
            entry.with_context(|| format!("reading the build roots at {}", roots.display()))?;
        let name = entry.file_name();
        if name
            .to_str()
            .is_some_and(|host| lock.hosts().contains_key(host))
        {
            continue;
        }
        let link = entry.path();
        std::fs::remove_file(&link)
            .with_context(|| format!("releasing the build root at {}", link.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc::channel;

    use super::*;

    /// Returns the lock crate's committed data repo, read as the workspace's
    /// authored ground truth.
    ///
    /// Nothing here writes to it.
    fn locked() -> Lock {
        let dir =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../lock/tests/fixture/clusters/dev");
        Cluster::open(&dir)
            .expect("the fixture cluster opens")
            .read_lock()
            .expect("the fixture lock verifies")
    }

    /// Returns `name` as a host name.
    fn host(name: &str) -> Name {
        name.parse().expect("a host name")
    }

    /// The options a build runs under name the lock's belmont exactly once,
    /// and the link nix writes to is this host's under the roots.
    ///
    /// nix reads the first `rev` a reference carries and drops the rest, so a
    /// second would evaluate a belmont the lock does not declare.
    #[test]
    fn a_build_evaluates_the_belmont_the_lock_declares() {
        let lock = locked();
        let roots = Path::new("/var/lib/belmont-builder/roots");
        let (items, _backlog) = channel(1);
        let (link, options) = options(roots, &host("dev-3"), &lock, 4, 2, items);

        assert_eq!(link, roots.join("dev-3"));
        let rev = &lock.belmont().rev;
        let flake = options.flake().expect("the reference pins");
        assert_eq!(flake.matches("rev=").count(), 1, "{flake}");
        assert!(flake.ends_with(&format!("rev={rev}")), "{flake}");
    }

    /// The sweep keeps the roots of hosts the lock declares and releases every
    /// other link — a host dropped from the lock, and whatever a kill mid-pass
    /// left behind.
    #[test]
    fn the_sweep_keeps_the_roots_of_declared_hosts() {
        let lock = locked();
        let roots = tempfile::tempdir().unwrap();
        for name in ["dev-3", "local-server", "retired", "dev-3.tmp"] {
            std::fs::write(roots.path().join(name), name).unwrap();
        }

        sweep(roots.path(), &lock).unwrap();

        let mut kept: Vec<String> = std::fs::read_dir(roots.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        kept.sort();
        assert_eq!(kept, ["dev-3", "local-server"]);

        // A roots directory the first build has not made yet holds no roots.
        sweep(&roots.path().join("absent"), &lock).unwrap();
    }

    /// A root releases its link when it is dropped, which is what hands the
    /// generation to nix's own collector once the blobs hold the bytes.
    #[test]
    fn a_dropped_root_releases_its_link() {
        let roots = tempfile::tempdir().unwrap();
        let link = roots.path().join("dev-3");
        std::fs::write(&link, "toplevel").unwrap();

        drop(Root::held(link.clone()));
        assert!(!link.exists());

        // A build that linked nothing releases nothing.
        drop(Root::default());
    }
}
