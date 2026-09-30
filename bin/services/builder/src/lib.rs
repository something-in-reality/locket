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
//! use std::convert::Infallible;
//! use std::sync::Arc;
//!
//! use belmont_log::Dial;
//! use builder::{Builder, Config};
//! use identity::Name;
//!
//! # async fn watch(cluster: Name, store: object::Store, dial: Arc<dyn Dial>) -> Infallible {
//! let config = Config::new("https://example.invalid/infra", 4, 0);
//! Builder::new(cluster, config, store, dial).run().await
//! # }
//! ```

mod edge;
mod error;
mod pass;
mod state;

use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use belmont_log::{Dial, Log, Position};
use identity::Name;
use lock::Remote;

use edge::{Edge, Nix};
pub use error::{Error, Result};
use state::Shared;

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

/// The pace: how often a pass runs with no record to wake it.
///
/// It carries the poll of remote main and the retry of a failed digest. The
/// other wake is this builder's own fold reading a record: every level a pass
/// acts on is one the log records, so a pass publishes the level and the pass
/// the fold's read wakes acts on it.
const POLL: Duration = Duration::from_secs(30);

/// How many of a build's items may be waiting to enter its transcript.
///
/// The channel is what holds the build to the store's pace: full, the run's
/// own pipe applies the backpressure, and nothing is dropped.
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

/// The builder: the edge it reaches nix, the data repo and the blob store
/// through, and the way it reaches the log.
///
/// Cloning shares both.
#[derive(Clone, Debug)]
pub struct Builder {
    edge: Arc<dyn Edge>,
    dial: Arc<dyn Dial>,
}

impl Builder {
    /// Returns the builder for `cluster`, watching the repo `config` names,
    /// building into `store` and reaching the log through `dial`.
    #[must_use]
    pub fn new(cluster: Name, config: Config, store: object::Store, dial: Arc<dyn Dial>) -> Self {
        let edge = Nix::new(
            cluster,
            Remote::new(config.repo),
            store,
            config.state.join(ROOTS),
            config.jobs,
            config.cores,
        );
        Builder {
            edge: Arc::new(edge),
            dial,
        }
    }

    /// Returns the builder with `edge` in nix's place. The crate's tests
    /// stand the loop against a scripted one.
    #[cfg(test)]
    pub(crate) fn with(edge: Arc<dyn Edge>, dial: Arc<dyn Dial>) -> Self {
        Builder { edge, dial }
    }

    /// Watches remote main, forever.
    ///
    /// Each round takes two connections of its own — the fold's, and the one
    /// every record goes out on — and holds them until one dies. A round that
    /// dies re-derives from a fresh replay, so recovery and steady state are
    /// the same code.
    pub async fn run(&self) -> Infallible {
        belmont_log::rounds(&*self.dial, "builder", |events: Log| async move {
            let publisher = self.dial.dial().await.map_err(Error::Dial)?;
            self.follow(&events, publisher).await
        })
        .await
    }

    /// Folds the event topic from offset zero and runs a pass on the builder's
    /// pace, forever.
    ///
    /// The fold and the passes are two tasks: the fold reads, the passes act,
    /// and neither waits on the other. Every guard a pass takes is derived
    /// from the fold, so a record this builder published and has not read back
    /// is published again and the fold reduces the duplicates to one state.
    ///
    /// `log` is the fold's own connection and `publisher` is the one every
    /// record goes out on: one connection serialises every exchange on it, so
    /// the two are two opens and never one handle twice.
    ///
    /// # Errors
    ///
    /// [`Error::Log`] when the fold's read stops, and whatever a pass refuses
    /// with.
    async fn follow(&self, log: &Log, publisher: Log) -> Result<()> {
        let state = Shared::default();
        let fold = state::reduce(state.clone());
        let mut at = fold.position();
        tokio::select! {
            result = fold.follow(log, CONSUMER) => Ok(result?),
            result = self.passes(&state, &mut at, &publisher) => result,
        }
    }

    /// Runs a pass per wake, forever, over the state the fold beside it
    /// writes.
    ///
    /// A wake is a record this builder's fold read or [`POLL`] with none. Each
    /// level a pass acts on is read from the fold, so the pass that publishes
    /// a level and the pass that acts on it are two, and the fold's read is
    /// what carries the builder from one to the other.
    ///
    /// The first pass waits for the replay, so no pass ever reads an empty
    /// fold as a cluster with nothing built.
    async fn passes(&self, state: &Shared, at: &mut Position, publisher: &Log) -> Result<()> {
        at.replayed().await?;
        let mut pace = tokio::time::interval_at(tokio::time::Instant::now() + POLL, POLL);
        // A long pass must not be followed by a burst of catch-up ticks.
        pace.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            self.pass(state, publisher).await?;
            tokio::select! {
                _ = pace.tick() => {}
                result = at.changed() => result?,
            }
        }
    }
}
