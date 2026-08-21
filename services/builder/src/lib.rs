//! The builder service, level-triggered: it folds the event topic, polls
//! remote main, resolves the revision the log records, and builds every host
//! of its cluster whose declaration has no instruction behind it. Every
//! attempt becomes a `Build` record, every closure becomes `PathInfo` records
//! and blobs this host serves, and a host that is ready becomes a `Deploy`.
//!
//! A library the daemon composes. Its whole state is its fold: no cursor, no
//! bookkeeping, and the only thing it writes down is a gc root nix itself
//! reads, so a restarted builder replays from offset zero and re-derives
//! everything it knows. It is scoped to the one cluster its credential names,
//! and it dials nothing it was not handed: the bytes it built are served from
//! its own store, and object hosts pull by folding the records it publishes.
//!
//! # Examples
//!
//! ```no_run
//! use belmont_log::Log;
//! use builder::{Builder, Config};
//! use identity::Name;
//!
//! # async fn watch(cluster: Name, store: object::Store, events: &Log, publisher: Log)
//! # -> builder::Result<()> {
//! let builder = Builder::new(cluster, Config::new("https://example.invalid/infra", 4, 0), store);
//! builder.follow(events, publisher).await
//! # }
//! ```

mod edge;
mod error;
mod pass;
mod state;

use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use belmont_log::{Log, Trigger};
use identity::Name;
use lock::Remote;

use edge::{Edge, Nix};
pub use error::{Error, Result};
use state::State;

/// The builder's home: where a built path is rooted until the blobs that carry
/// it are.
///
/// Its other expression is `StateDirectory=` in the daemon's `nix/`, one
/// directory away.
pub const STATE: &str = "/var/lib/belmont-builder";

/// The directory the build out-links live in, under [`Config::state`].
const ROOTS: &str = "roots";

/// This reader's name at the broker.
///
/// The fold commits no position and recovers by replay, so the name only has
/// to be its own.
const CONSUMER: &str = "builder";

/// The pace: how often a pass runs with nothing landing.
///
/// It carries the poll of remote main and the retry of a failed digest, so a
/// busy log, with other hosts' records arriving as batches, cannot drive
/// either without delay.
const POLL: Duration = Duration::from_secs(30);

/// How many of a build's items may be waiting to be published.
///
/// The channel is what holds the build to the log's pace: full, the run's own
/// pipe applies the backpressure, and nothing is dropped.
const BACKLOG: usize = 256;

/// What the daemon's builder section states, and where this host keeps what
/// it builds.
#[derive(Debug, Clone)]
pub struct Config {
    /// The data repo's git url, where the revisions published as `Head` come
    /// from.
    repo: String,
    /// nix `--max-jobs`: concurrent derivations.
    jobs: u32,
    /// nix `--cores`: cores per derivation; 0 gives each job the machine.
    cores: u32,
    /// This host's state directory.
    state: PathBuf,
}

impl Config {
    /// Returns the builder as the lock declares it.
    ///
    /// `state` is [`STATE`], where a builder host keeps what it builds and
    /// the daemon's unit is rendered against. It is the one value that is not
    /// the lock's.
    pub fn new(repo: impl Into<String>, jobs: u32, cores: u32) -> Self {
        Config {
            repo: repo.into(),
            jobs,
            cores,
            state: PathBuf::from(STATE),
        }
    }

    /// Puts the state directory in [`STATE`]'s place.
    #[must_use]
    pub fn state(self, path: impl Into<PathBuf>) -> Self {
        Config {
            state: path.into(),
            ..self
        }
    }
}

/// The builder: the store its builds land in, and the edge it reaches nix and
/// the data repo through.
///
/// Cloning shares both.
#[derive(Clone)]
pub struct Builder {
    store: object::Store,
    edge: Arc<dyn Edge>,
}

/// Prints the store: the edge is a boxed trait object, which carries no
/// `Debug`.
impl std::fmt::Debug for Builder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Builder")
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

/// Spells the lending shape rustc's higher-ranked `Send` inference needs.
///
/// An async closure borrowing the builder trips that inference, and the
/// daemon spawns [`Builder::follow`] as a task; the future this constrains
/// owns everything but the state it folds.
fn constrain<F>(f: F) -> F
where
    F: for<'a> FnMut(
        &'a mut State,
        Trigger,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>,
{
    f
}

impl Builder {
    /// Returns the builder for `cluster`, watching the repo `config` names
    /// and building into `store`.
    #[must_use]
    pub fn new(cluster: Name, config: Config, store: object::Store) -> Self {
        let edge = Nix::new(
            cluster,
            Remote::new(config.repo),
            store.clone(),
            config.state.join(ROOTS),
            config.jobs,
            config.cores,
        );
        Builder {
            store,
            edge: Arc::new(edge),
        }
    }

    /// Returns the builder with `edge` in nix's place. The crate's tests
    /// stand the loop against a scripted one.
    #[cfg(test)]
    pub(crate) fn with(store: object::Store, edge: Arc<dyn Edge>) -> Self {
        Builder { store, edge }
    }

    /// Folds the event topic from offset zero and runs a pass per trigger,
    /// forever.
    ///
    /// `log` is this fold's own connection and `publisher` is the one every
    /// record goes out on, taken by value: one connection serialises every
    /// exchange on it, so a shared handle would stall the fold's tail behind
    /// every publish. Two handles of one connection are refused here.
    ///
    /// # Errors
    ///
    /// [`Error::Connection`] when the two handles share a connection, and
    /// whatever a pass refuses with.
    pub async fn follow(&self, log: &Log, publisher: Log) -> Result<()> {
        if log.shares(&publisher) {
            return Err(Error::Connection);
        }
        // The derive is a plain closure returning a boxed future over its own
        // handles: a builder clone shares the store and the edge, and a
        // publisher clone shares the one connection the caller handed over,
        // which the pass alone uses.
        let builder = self.clone();
        state::reduce()
            .follow(
                log,
                CONSUMER,
                Some(POLL),
                constrain(move |state, trigger| {
                    let (builder, publisher) = (builder.clone(), publisher.clone());
                    Box::pin(async move { builder.pass(state, trigger, &publisher).await })
                }),
            )
            .await
    }
}
