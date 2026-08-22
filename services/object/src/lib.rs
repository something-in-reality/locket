//! The object service, closures by hash: a blob store every host serves on
//! the mesh, an index folded from the path-info and event topics, the binary
//! cache nix substitutes through, the fetch an object host must perform, and
//! GC over the fold.
//!
//! A closure is one object. Ingest writes each store path's nar as a blob and
//! then one hash sequence over them all, so holding a closure, fetching it and
//! keeping it are each one question rather than one per store path.
//!
//! A library the daemon composes. Nothing here dials a name it was not
//! handed: the transport is an argument, the provider half is a handler the
//! daemon routes on [`ALPN`], and the other object hosts arrive as [`Peers`].
//!
//! # Examples
//!
//! ```no_run
//! use std::path::Path;
//!
//! use object::{Policy, Retention, Store};
//!
//! # async fn open(dial: object::Dial) -> object::Result<()> {
//! let store = Store::open(Path::new(object::STATE), Policy::new(dial, Retention::Rooted)).await?;
//! let live = store.mark().await?;
//! println!("{} blobs survive the sweep", live.len());
//! # Ok(())
//! # }
//! ```

pub mod cache;
mod error;
mod gc;
pub mod index;
pub mod ingest;
mod peers;
pub mod replicate;

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use belmont_log::Log;
use futures_util::future::BoxFuture;
use iroh_blobs::api::Error as BlobsError;
use iroh_blobs::store::GcConfig;
use iroh_blobs::store::fs::FsStore;
use iroh_blobs::store::fs::options::Options;
use iroh_blobs::{BlobsProtocol, Hash};

pub use error::{Error, Result};
pub use gc::{Policy, Retention, SWEEP};
pub use index::Index;
/// The object service's wire: iroh-blobs' own protocol, served and dialed
/// under the name that crate publishes it as.
pub use iroh_blobs::ALPN;
/// The pooled, multi-provider fetch: one connection per peer for however many
/// blobs, per-provider failover, and the crate's own splitting of a hash
/// sequence across the peers that hold it.
pub use iroh_blobs::api::downloader::Downloader;
pub use peers::Peers;

/// The blob store's home. Its other expression is the `belmont.persist` entry
/// in `nix/`, one directory away.
pub const STATE: &str = "/var/lib/belmont-object";

/// How the store reaches the log at the moment of use.
///
/// A connection asked for per pass, the GC mark before each sweep, so the store
/// opens and serves with no log standing, and a log outage costs the asking
/// pass alone.
///
/// [`dial`] builds one from an async closure.
pub type Dial = Arc<
    dyn Fn() -> BoxFuture<'static, Result<Log, Box<dyn std::error::Error + Send + Sync>>>
        + Send
        + Sync,
>;

/// Returns the [`Dial`] `f` is: the constructor.
pub fn dial<F, Fut>(f: F) -> Dial
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Log, Box<dyn std::error::Error + Send + Sync>>> + Send + 'static,
{
    Arc::new(move || Box::pin(f()))
}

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
///
/// The two halves are public because a `Store` is a bundle rather than an
/// invariant: the daemon composes them and the crate's own tests read the
/// blob set directly, which is the reason `C-STRUCT-PRIVATE` asks for.
#[derive(Clone)]
pub struct Store {
    /// The bytes this host holds, content-addressed.
    pub blobs: FsStore,
    /// The log folded into what this host knows about them.
    pub index: Index,
    dial: Dial,
    /// The retention window past rootedness. Zero under [`Retention::Rooted`].
    grace: std::time::Duration,
}

/// Prints the index and the retention window: the dial is a boxed closure,
/// which carries no `Debug`.
impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("index", &self.index)
            .field("grace", &self.grace)
            .finish_non_exhaustive()
    }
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
        let grace = policy.retention.window();
        let mut options = Options::new(dir);
        options.gc = Some(GcConfig {
            interval: policy.sweep,
            add_protected: Some(gc::protect(
                policy.dial.clone(),
                opened.clone(),
                grace,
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
            grace,
        })
    }

    /// Returns the provider half, for the daemon's handler table: a host
    /// serves whatever blobs it holds, to anyone who asks.
    #[must_use]
    pub fn protocol(&self) -> BlobsProtocol {
        BlobsProtocol::new(&self.blobs, None)
    }

    /// Returns the pooled fetch this host reads blobs through, on `endpoint`.
    ///
    /// One per host, shared by replication and the cache: the pool is what
    /// makes a closure's worth of blobs one connection per peer, and a pool
    /// built per pass would be one connection per pass instead.
    #[must_use]
    pub fn downloader(&self, endpoint: &mesh::Endpoint) -> Downloader {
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

    /// Folds the path-info and event topics into the index from offset zero,
    /// then keeps folding, forever.
    ///
    /// `log` is this read's own handle: one connection serialises every
    /// exchange on it.
    ///
    /// # Errors
    ///
    /// [`Error::Log`] when the fold's read stops.
    pub async fn follow(&self, log: &Log) -> Result<()> {
        index::follow(log, self.index.clone()).await
    }

    /// Marks on demand: a connection of its own, a replay of its own, and the
    /// liveness derived from it.
    ///
    /// Every blob named here must survive the sweep. A mark short of its
    /// fixpoint answers with the refusal instead.
    ///
    /// # Panics
    ///
    /// Panics if the index lock was poisoned by a panicking fold handler.
    ///
    /// # Errors
    ///
    /// [`Error::Dial`] when the store reaches no log,
    /// [`Error::Log`] when the replay does not finish, and
    /// [`Error::Record`] when a rooting deploy leaves
    /// the mark short of its fixpoint.
    pub async fn mark(&self) -> Result<HashSet<Hash>> {
        let log = (self.dial)().await.map_err(Error::Dial)?;
        gc::mark(&log, self.grace).await
    }
}

#[cfg(test)]
mod tests {
    // The ALPN is iroh-blobs' own and this is where it is pinned. An iroh-blobs
    // bump that moves it would make hosts mid-rollout mutually unreachable on
    // the object wire, and the symptom "object hosts still lack N blobs" names
    // durability rather than the protocol.
    #[test]
    fn object_wire_is_the_alpn_iroh_blobs_publishes() {
        assert_eq!(super::ALPN, b"/iroh-bytes/4");
    }
}
