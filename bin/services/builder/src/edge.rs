//! The pass's edge: everything it touches that is not the log. The data repo
//! it watches, the revisions it resolves, the closures nix realises and the
//! bytes they become. [`Nix`] is the service's; the crate's tests stand their
//! own across it, so the loop runs with no network and no nix.

use std::io;
use std::path::{Path, PathBuf};

use build::{Build, Category, Options};
use bytes::Bytes;
use futures_util::Stream;
use futures_util::future::BoxFuture;
use identity::Name;
use lock::{Cluster, Lock, Remote};
use object::{Blob, Closure};
use proc::Item;
use protocol::{Rev, StorePath};
use tokio::sync::mpsc::Receiver;
use tokio::sync::mpsc::Sender;
use tokio::task::block_in_place;
use tracing::trace;

use crate::error::{Error, Result};

/// One revision, resolved: the revision itself, the cluster its tree declares
/// and the lock that tree verifies to.
///
/// Every host of a pass is derived from these three.
pub(crate) struct Resolved {
    pub(crate) rev: Rev,
    pub(crate) cluster: Cluster,
    pub(crate) lock: Lock,
}

/// What a build realised: the store path nix printed, and the root holding
/// it until the blobs that carry it are rooted.
pub(crate) struct Realised {
    pub(crate) path: StorePath,
    pub(crate) root: GcRoot,
}

/// The edge itself.
pub(crate) trait Edge: std::fmt::Debug + Send + Sync {
    /// Returns the head of the data repo's default branch: the sensor a pass
    /// reads main with.
    fn head(&self) -> BoxFuture<'_, Result<Rev>>;

    /// Returns this builder's cluster at `rev`, opened over the fetched tree
    /// and verified.
    fn resolve<'a>(&'a self, rev: &'a Rev) -> BoxFuture<'a, Result<Resolved>>;

    /// Builds `host`'s closure, sending every item nix produces to `items` as
    /// it arrives.
    fn build<'a>(
        &'a self,
        at: &'a Resolved,
        host: &'a Name,
        items: Sender<Item>,
    ) -> BoxFuture<'a, Result<Realised>>;

    /// Ingests one build's words into the store this host serves and returns
    /// the blob holding them, pinned until a record names it.
    ///
    /// The stream ends when every sender of `backlog` is dropped, which is
    /// what makes the transcript a value with an address.
    fn transcript(&self, backlog: Receiver<Item>) -> BoxFuture<'_, Result<Blob>>;

    /// Ingests `toplevel`'s closure into the store this host serves and
    /// returns it as one object, pinned until a record names it.
    fn ingest<'a>(&'a self, toplevel: &'a StorePath) -> BoxFuture<'a, Result<Closure>>;

    /// Releases the out-links of hosts `lock` does not declare.
    ///
    /// A link is a gc root, so one left behind by a host dropped from the lock
    /// holds its last generation in the store forever.
    fn release(&self, lock: &Lock) -> Result<()>;
}

/// A gc root over a built path: nix links what it realises here, so its own
/// collector cannot take it while the pass is still ingesting.
///
/// Dropping the root removes the link, which is how it is released once the
/// blobs hold the bytes. The default is the root of a build that linked
/// nothing.
#[derive(Default)]
pub(crate) struct GcRoot(Option<PathBuf>);

impl GcRoot {
    /// Returns the root a build's out-link is.
    fn held(link: PathBuf) -> Self {
        GcRoot(Some(link))
    }
}

impl Drop for GcRoot {
    fn drop(&mut self) {
        if let Some(link) = &self.0 {
            // A build that failed leaves no link, which is the ordinary
            // release of a root that was never taken.
            if let Err(e) = std::fs::remove_file(link) {
                trace!(link = %link.display(), error = &e as &dyn std::error::Error, "the build root is already released");
            }
        }
    }
}

/// The service's edge: gix lists the remote's refs, nix fetches a revision
/// and realises a closure, and the store this host serves takes the bytes.
#[derive(Debug)]
pub(crate) struct Nix {
    /// The cluster this builder serves: its credential's, and the one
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
        Box::pin(async move { block_in_place(|| Ok(self.remote.head()?)) })
    }

    fn resolve<'a>(&'a self, rev: &'a Rev) -> BoxFuture<'a, Result<Resolved>> {
        Box::pin(async move {
            let clusters = self
                .remote
                .fetch(rev)
                .await
                .map_err(|e| Error::Fetch(Box::new(e)))?;
            // The verification walks the tree, which blocks, so it is
            // announced to the runtime.
            block_in_place(|| {
                let cluster = clusters
                    .into_iter()
                    .find(|cluster| cluster.name() == &self.cluster)
                    .ok_or_else(|| Error::Cluster {
                        cluster: self.cluster.clone(),
                        rev: *rev,
                    })?;
                let lock = cluster
                    .lock()
                    .map_err(|e| Error::Declaration(Box::new(e)))?;
                Ok(Resolved {
                    rev: *rev,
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
            fs_err::create_dir_all(&self.roots)?;
            let (link, options) = options(&self.roots, host, self.jobs, self.cores, items);
            // Taken before the build so a build that fails part way releases
            // whatever nix did link.
            let root = GcRoot::held(link);
            let path = Category::new(&at.lock, host)?
                .build(&at.lock, &at.cluster, host, &options)
                .await?;
            Ok(Realised { path, root })
        })
    }

    fn transcript(&self, backlog: Receiver<Item>) -> BoxFuture<'_, Result<Blob>> {
        Box::pin(async move { Ok(self.store.add_stream(words(backlog)).await?) })
    }

    fn ingest<'a>(&'a self, toplevel: &'a StorePath) -> BoxFuture<'a, Result<Closure>> {
        Box::pin(async move { Ok(self.store.ingest(toplevel).await?) })
    }

    fn release(&self, lock: &Lock) -> Result<()> {
        release(&self.roots, lock)
    }
}

/// Returns a build's words as the stream the blob store takes: each line as
/// it was written, newline-terminated, in the order the two streams arrived.
///
/// A transcript is what a terminal showed, so the pipe a line came from is not
/// part of it. The exit rides back in the build's own answer, so it is not
/// part of it either.
pub(crate) fn words(
    backlog: Receiver<Item>,
) -> impl Stream<Item = io::Result<Bytes>> + Send + Sync + 'static {
    futures_util::stream::unfold(backlog, |mut backlog| async move {
        loop {
            match backlog.recv().await? {
                Item::Line { text, .. } => {
                    return Some((Ok(Bytes::from(format!("{text}\n"))), backlog));
                }
                Item::Exit(_) => {}
            }
        }
    })
}

/// Returns one host's build: the out-link nix writes its result to, and the
/// options that name it.
///
/// Both come from the one join, so the root this pass holds and the link nix
/// writes cannot drift.
fn options(
    roots: &Path,
    host: &Name,
    jobs: u32,
    cores: u32,
    items: Sender<Item>,
) -> (PathBuf, Options) {
    let link = roots.join(host.as_str());
    let options = Options::default()
        .jobs(jobs)
        .cores(cores)
        .out_link(link.clone())
        .items(items);
    (link, options)
}

/// Releases every out-link under `roots` naming a host `lock` does not
/// declare.
///
/// A directory that does not exist yet holds no roots; the first build makes
/// it.
fn release(roots: &Path, lock: &Lock) -> Result<()> {
    let entries = match fs_err::read_dir(roots) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if name
            .to_str()
            .is_some_and(|host| lock.hosts().contains_key(host))
        {
            continue;
        }
        let link = entry.path();
        fs_err::remove_file(&link)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc::channel;

    use super::*;

    // Returns the lock crate's committed data repo, read as the workspace's
    // authored ground truth.
    //
    // Nothing here writes to it.
    fn locked() -> Lock {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../crates/lock/tests/fixture/clusters/dev");
        Cluster::open(&dir)
            .expect("the fixture cluster opens")
            .lock()
            .expect("the fixture lock verifies")
    }

    // Returns `name` as a host name.
    fn host(name: &str) -> Name {
        name.parse().expect("a host name")
    }

    // The out-link nix writes and the root this pass holds come from the one
    // join, so they cannot drift.
    #[test]
    fn a_build_links_its_root_under_the_hosts_name() {
        let roots = Path::new("/var/lib/belmont-builder/roots");
        let (items, _backlog) = channel(1);
        let (link, _options) = options(roots, &host("dev-3"), 4, 2, items);

        assert_eq!(link, roots.join("dev-3"));
    }

    #[test]
    fn release_keeps_the_roots_of_declared_hosts() {
        let lock = locked();
        let roots = tempfile::tempdir().unwrap();
        for name in ["dev-3", "local-server", "retired", "dev-3.tmp"] {
            std::fs::write(roots.path().join(name), name).unwrap();
        }

        release(roots.path(), &lock).unwrap();

        let mut kept: Vec<String> = std::fs::read_dir(roots.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        kept.sort();
        assert_eq!(kept, ["dev-3", "local-server"]);

        // A roots directory the first build has not made yet holds no roots.
        release(&roots.path().join("absent"), &lock).unwrap();
    }

    // Releasing the link hands the generation to nix's own collector once the
    // blobs hold the bytes.
    #[test]
    fn dropped_root_releases_its_link() {
        let roots = tempfile::tempdir().unwrap();
        let link = roots.path().join("dev-3");
        std::fs::write(&link, "toplevel").unwrap();

        drop(GcRoot::held(link.clone()));
        assert!(!link.exists());

        // A build that linked nothing releases nothing.
        drop(GcRoot::default());
    }
}
