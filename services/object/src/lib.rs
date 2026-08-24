//! The object service, closures by hash: a blob store every host serves on
//! the mesh, an index folded from the path-info and event topics, the binary
//! cache nix substitutes through, the fetch an object host must perform, and
//! GC over the fold.
//!
//! A closure is one object. Ingest writes each store path's nar as a blob and
//! then one hash sequence over them all, so holding a closure, fetching it and
//! keeping it are each one question rather than one per store path.
//!
//! A library the daemon composes, and it owns its own loops: [`Store::serve`]
//! is everything a host serves, [`Store::ingest`] is what a builder puts into
//! it. Nothing here dials a name it was not handed — the transport is an
//! argument, the way to the log is a [`belmont_log::Dial`], the provider half
//! is a handler the daemon routes on [`ALPN`], and the other object hosts
//! arrive on a watched [`protocol::Topology`]. The wire is read-only: a store
//! holds what this host's own ingest and its own pull put there.
//!
//! # Examples
//!
//! ```no_run
//! use std::path::Path;
//! use std::sync::Arc;
//!
//! use object::{Policy, Retention, Store};
//!
//! # async fn hold(dial: Arc<dyn belmont_log::Dial>, toplevel: &protocol::StorePath)
//! # -> object::Result<()> {
//! let store = Store::open(Path::new(object::STATE), Policy::new(dial, Retention::Rooted)).await?;
//! let closure = store.ingest(toplevel).await?;
//! println!("{} store paths under {}", closure.path_infos.len(), closure.blob);
//! # Ok(())
//! # }
//! ```

mod cache;
mod error;
mod gc;
mod index;
mod ingest;
mod peers;
mod provider;
mod replicate;
#[cfg(test)]
mod tests;

use std::convert::Infallible;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use belmont_log::{Dial, Log};
use iroh_blobs::BlobsProtocol;
use iroh_blobs::api::Error as BlobsError;
use iroh_blobs::api::downloader::Downloader;
use iroh_blobs::store::GcConfig;
use iroh_blobs::store::fs::FsStore;
use iroh_blobs::store::fs::options::Options;
use protocol::Topology;
use tokio::net::TcpListener;
use tracing::info;

pub use error::{Error, Result};
pub use gc::{Policy, Retention};
pub use ingest::{Blob, Closure};
/// The object service's wire: iroh-blobs' own protocol, served and dialed
/// under the name that crate publishes it as.
pub use iroh_blobs::ALPN;

use index::Index;
use peers::Watch;

/// The blob store's home. Its other expression is the `belmont.persist` entry
/// in `nix/`, one directory away.
pub const STATE: &str = "/var/lib/belmont-object";

/// How long a dial to another object host may take.
///
/// The connection pool's own default is a second, which is a local network's
/// number: a mesh dial resolves an endpoint id and punches a hole first.
const DIAL: std::time::Duration = std::time::Duration::from_secs(30);

/// How long a peer's connection is held with nothing on it.
///
/// The pool's own default is five seconds. nix realises a closure one nar at a
/// time with a store write between each, so anything that short would open a
/// connection per nar; this holds one open across the gaps.
const IDLE: std::time::Duration = std::time::Duration::from_mins(1);

/// How long reading one nar through the mesh may take.
///
/// A stalled peer costs this much and the request answers as a miss; a healthy
/// transfer of the largest single nar sits far inside it. Replication is
/// bounded by its own pass instead, because what it fetches is a whole
/// closure.
pub(crate) const FETCH: std::time::Duration = std::time::Duration::from_mins(10);

/// The blobs one host holds, and the index it folded them against. Cloning
/// shares both.
#[derive(Clone, Debug)]
pub struct Store {
    /// The bytes this host holds, content-addressed.
    blobs: FsStore,
    /// The log folded into what this host knows about them.
    index: Index,
    /// How the mark reaches the log, dialed afresh per sweep.
    ///
    /// The retention window rides with it, in the protect callback the sweep
    /// calls: nothing a `Store` answers depends on a window, because what an
    /// object host holds is what the deploys root.
    dial: Arc<dyn Dial>,
}

impl Store {
    /// Opens the store at `dir` under `policy`.
    ///
    /// GC is live from the first sweep: the mark replays the policy's log,
    /// and a replay that cannot complete aborts the sweep rather than
    /// deleting on a partial state.
    ///
    /// # Panics
    ///
    /// Panics unless a tokio runtime is running: the sweep's mark is
    /// delegated to it.
    ///
    /// # Errors
    ///
    /// [`Error::Blobs`] when the store does not load.
    pub async fn open(dir: &Path, policy: Policy) -> Result<Self> {
        // The protect callback has to exist before the store it protects, so
        // the store reaches itself through a cell filled the instant `load`
        // returns. A sweep that somehow fires before that aborts.
        let opened: Arc<OnceLock<FsStore>> = Arc::default();
        let mut options = Options::new(dir);
        options.gc = Some(GcConfig {
            interval: policy.sweep,
            add_protected: Some(gc::protect(
                policy.dial.clone(),
                opened.clone(),
                policy.retention.window(),
                tokio::runtime::Handle::current(),
            )),
        });
        let blobs = FsStore::load_with_opts(dir.join("blobs.db"), options)
            .await
            .map_err(BlobsError::other)?;
        let _ = opened.set(blobs.clone());
        Ok(Self {
            blobs,
            index: Index::default(),
            dial: policy.dial,
        })
    }

    /// Shuts the store down: the last write batch is committed and the
    /// database closed.
    ///
    /// The meta actor accumulates commands into one redb transaction and
    /// commits when the batch fills or its timer fires, so a process that
    /// exits without this leaves up to a batch window of blob metadata
    /// uncommitted while the data files are already on disk: bytes the log
    /// says this host holds and its own index no longer names. The shutdown
    /// rides the same command queue, so the pending batch commits ahead of it.
    ///
    /// A store with a collection interval never terminates by dropping, since
    /// the sweep holds a handle of its own, so this is the exit.
    ///
    /// # Errors
    ///
    /// [`Error::Blobs`] when the store does not answer.
    pub async fn shutdown(&self) -> Result<()> {
        self.blobs.shutdown().await.map_err(BlobsError::other)?;
        Ok(())
    }

    /// Returns the provider half, for the daemon's handler table: a host
    /// serves whatever blobs it holds and refuses every write into it.
    ///
    /// Which peers reach the handler at all is the endpoint's own rule, so
    /// what this decides is what an admitted peer may ask for.
    ///
    /// # Panics
    ///
    /// Panics unless a tokio runtime is running: the answering half is
    /// delegated to it.
    #[must_use]
    pub fn protocol(&self) -> BlobsProtocol {
        provider::protocol(&self.blobs)
    }

    /// Binds everything this host serves and returns the task that runs it.
    ///
    /// Three loops beside each other, none of which ends: the index fold, the
    /// replication pass an object host reconciles on, and the binary cache
    /// nix substitutes through. `topology` is the newest `Deploy`'s, read at
    /// each moment of use, so this host's role and the peers it asks are
    /// derived rather than fixed at the boot.
    ///
    /// The cache's address is this host's own (`protocol/machine.json`), so
    /// it binds here, where a bind that does not take is a boot failure an
    /// operator reads rather than a task that quietly never serves.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the binary cache does not bind.
    pub async fn serve(
        self,
        endpoint: iroh::Endpoint,
        topology: tokio::sync::watch::Receiver<Option<Topology>>,
    ) -> Result<impl Future<Output = Infallible> + Send> {
        let listener = TcpListener::bind(cache::ADDR).await?;
        info!(addr = %cache::ADDR, "serving the binary cache");
        let hosts = Watch::new(topology, endpoint.id());
        // One connection pool for this host: replication and the cache's
        // read-through share it, so a closure's worth of blobs is one
        // connection per peer rather than one per blob.
        let downloader = self.downloader(&endpoint);
        let folding = self.clone();
        let replicating = replicate::run(self.clone(), downloader.clone(), hosts.clone());
        let caching = cache::serve(listener, cache::Cache::new(self, downloader, hosts));
        Ok(async move {
            tokio::select! {
                never = folding.follow() => never,
                never = replicating => never,
                never = caching => never,
            }
        })
    }

    /// Returns the pooled fetch this host reads blobs through, on `endpoint`.
    fn downloader(&self, endpoint: &iroh::Endpoint) -> Downloader {
        Downloader::new_with_opts(
            &self.blobs,
            endpoint,
            iroh_blobs::util::connection_pool::Options {
                connect_timeout: DIAL,
                idle_timeout: IDLE,
                ..Default::default()
            },
        )
    }

    /// Folds the path-info and event topics into the index, forever.
    ///
    /// Each round is a connection of its own replayed from offset zero into an
    /// index emptied at the replay: no position is committed anywhere, so a
    /// round that dies re-derives.
    async fn follow(&self) -> Infallible {
        belmont_log::rounds(&*self.dial, "index fold", |log: Log| {
            let index = self.index.clone();
            async move { index::follow(&log, index).await }
        })
        .await
    }
}
