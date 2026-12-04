//! [`Seat`]: what the process of a store host does with the log: leads it, follows it into its
//! own store until its leader ends it there, hands it over, keeps a copy of it, or none of these,
//! dialling the log's id as any other host does.
//!
//! The log is served by the host its newest `Declaration` names first in `store`, whose system
//! carries the log's seed; a host named follows the log into its own store until the leader ends
//! it, then leads it. Where a process holding the seed starts is decided once, from the store's
//! mode and how the log's id answers ([`start`]). A leader hands the log over once the host the
//! newest `Declaration` names runs its system ([`protocol::fold::Ref::successor`]), and the
//! process then ends, to start again; a follower leads in the same process once it reads the end
//! marker. Every other store host's process replicates the log: it follows the log's id into its
//! own store without end, so the leader it reaches after a move is the next one, and the store it
//! holds when it is named makes its follow a short one.

use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context as _, Result, bail};
use identity::{Id, Seed};
use iroh::Endpoint;
use iroh::protocol::Router;
use log::Log;
use log::server::{Asked, Mode, Server};
use protocol::Folds;
use protocol::Relay;
use protocol::admission::{self, Admission};
use tokio::sync::watch;
use tracing::{debug, info};

use crate::platform::{Bound, Platform};
use crate::tasks::supervisor::{Restart, Task};

/// The log's store in the state directory.
pub(crate) const LOG: &str = "log";

/// Where a process that holds the log's seed starts with the log ([`start`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Start {
    /// Lead the log: bind the log's key and serve the store.
    Lead,
    /// Follow the log into the store to its end marker, then lead it.
    Follow,
    /// Serve the store, on which the log has ended, to the host named for the log alone, until it
    /// acknowledges the end marker.
    HandOver,
    /// Neither: dial the log's id as any other host does.
    Plain,
    /// Follow the log into the store without end, never leading it: a store host without the
    /// log's seed.
    Replicate,
}

/// Returns where a process that holds the log's seed starts with the log, from `store`: its
/// store's mode and how the log's id answered it as a follower ([`log::server::ask`]), or `None`
/// when it has no store.
///
/// An absent store bootstraps; any other store asks the log's id first; opened, follow to the
/// marker then serve; refused, plain; unanswered, a replica waits, an ended holder serves the
/// stream to the named host only, a primary serves.
pub(crate) fn start(store: Option<(Mode, Asked)>) -> Start {
    match store {
        None => Start::Lead,
        Some((_, Asked::Opened)) => Start::Follow,
        Some((_, Asked::Refused)) => Start::Plain,
        Some((Mode::Replica, Asked::Unanswered)) => Start::Follow,
        Some((Mode::Ended(_), Asked::Unanswered)) => Start::HandOver,
        Some((Mode::Leader, Asked::Unanswered)) => Start::Lead,
    }
}

/// The log's seat on a store host: the log's store, its id, the key a host whose system carries
/// it leads with, where the process started with it, the host's endpoint and admission, the
/// relay the log's endpoint binds on, and the router that serves the log while the host leads it.
pub(crate) struct Seat {
    server: Server,
    log: Id<identity::Log>,
    seed: Option<Seed<identity::Log>>,
    start: Start,
    endpoint: Endpoint,
    admission: Admission,
    relay: Relay,
    router: Mutex<Option<Router>>,
}

impl Seat {
    /// Opens the log's store below `state`, its writers and its followers the ones `admission`
    /// answers for, and decides where the process starts with the log `log`. With the log's
    /// `seed`, that is [`start`], asking the log's id, dialled with `endpoint`, the host's, when
    /// there is a store; without it, the store, created as a replica if absent, replicates the
    /// log. The log's endpoint binds on `relay`, with `admission` as its hook. The store is on
    /// `machine`, the machine's identity, given with the seed ([`Server::machine`]).
    ///
    /// # Errors
    ///
    /// The store failing to open.
    pub(crate) async fn open(
        state: &std::path::Path,
        log: Id<identity::Log>,
        (seed, machine): (Option<Seed<identity::Log>>, Option<&str>),
        endpoint: &Endpoint,
        admission: &Admission,
        relay: Relay,
    ) -> Result<Seat> {
        let dir = state.join(LOG);
        let existed = Server::exists(&dir);
        if seed.is_none() {
            Server::create_replica(&dir)?;
        }
        let (writes, follows) = (admission.clone(), admission.clone());
        let server = Server::open(&dir, move |author, topic| writes.writes(author, topic))?
            .machine(machine)?
            .follows(move |endpoint| follows.follows(endpoint));
        let (store, start) = match &seed {
            None => (None, Start::Replicate),
            Some(_) if existed => {
                let asked = log::server::ask(endpoint, log, log::ANSWER).await;
                let store = Some((server.mode(), asked));
                (store, start(store))
            }
            Some(_) => (None, start(None)),
        };
        info!(?store, ?start, "log seed held");
        Ok(Seat {
            server,
            log,
            seed,
            start,
            endpoint: endpoint.clone(),
            admission: admission.clone(),
            relay,
            router: Mutex::new(None),
        })
    }

    /// Returns whether the process leads the log from its start: it leads it or hands it over.
    pub(crate) fn leads(&self) -> bool {
        matches!(self.start, Start::Lead | Start::HandOver)
    }

    /// Returns the client of the log the process's tasks use, dialled with `endpoint`: the store
    /// in process where the process leads or hands over the log, the log's id folded through the
    /// store where it follows to lead, and the log's id where it replicates or does neither.
    pub(crate) fn client(&self, endpoint: &Endpoint) -> Log {
        let dialled = || Log::new(endpoint.clone(), self.log);
        match self.start {
            Start::Lead | Start::HandOver => self.server.client(endpoint),
            Start::Follow => dialled().reading_from(&self.server.client(endpoint)),
            Start::Plain | Start::Replicate => dialled(),
        }
    }

    /// Runs the seat until the process ends: a leader serves the log until it has handed it over
    /// ([`Server::hand_over`]) to the host the newest `Declaration` of `folds` names once that
    /// host, `host`'s successor, runs its system; an ended store is served until its follower
    /// acknowledges the end, or for [`log::ANSWER`] after the end is sent, when the process ends
    /// to ask the log's id again; a follower follows the log, dialled with the host's endpoint, to
    /// its end marker, serves it, and then acknowledges the marker, so the log's id answers before
    /// the former leader releases it. `leads` holds whether the process leads the log. The log's
    /// endpoint binds through `platform`. Returns once
    /// the log is handed over, after which the process ends, to start again; a seat that neither
    /// leads nor follows never returns, nor does one that replicates, which follows the log
    /// without end, asking again every [`log::ANSWER`] while the log refuses it.
    ///
    /// # Errors
    ///
    /// The log's endpoint failing to bind, the log refusing this host as its follower, the log
    /// ending for a replica, whose host lacks the seed to lead it, and the store failing.
    pub(crate) async fn run(
        &self,
        platform: &impl Platform,
        folds: &mut Folds,
        host: Id<identity::Host>,
        leads: &watch::Sender<bool>,
    ) -> Result<()> {
        match self.start {
            Start::Plain => std::future::pending().await,
            Start::Replicate => return self.replicate().await,
            Start::HandOver => {
                self.bind(platform, leads).await?;
            }
            Start::Lead => {
                self.bind(platform, leads).await?;
                folds
                    .wait_for(|folds| folds.successor(host).is_some())
                    .await?;
            }
            Start::Follow => {
                let ended = self.server.follow(&self.endpoint, self.log).await;
                let ended = ended.context("failed to follow the log")?;
                self.bind(platform, leads).await?;
                ended.acknowledge().await;
                folds
                    .wait_for(|folds| folds.successor(host).is_some())
                    .await?;
            }
        }
        if self.server.hand_over(log::ANSWER).await? {
            info!("handed log over");
        } else {
            info!(
                "the follower has not acknowledged the end; the process ends, to ask the log's id \
                 again"
            );
        }
        Ok(())
    }

    /// Follows the log into the store without end, asking again every [`log::ANSWER`] while the
    /// log refuses this host as its follower.
    async fn replicate(&self) -> Result<()> {
        loop {
            match self.server.follow(&self.endpoint, self.log).await {
                Ok(ended) => bail!(
                    "log ended at {}, and host lacks the log's seed",
                    ended.end()
                ),
                Err(log::Error::Refused { reason }) => {
                    debug!(reason, "log refused host as follower");
                    tokio::time::sleep(log::ANSWER).await;
                }
                Err(error) => return Err(error).context("failed to follow the log"),
            }
        }
    }

    /// Binds the log's endpoint under its seed's key through `platform` on the seat's relay, with
    /// the host's admission as its hook, serves admission and the log there, and sets `leads`.
    async fn bind(&self, platform: &impl Platform, leads: &watch::Sender<bool>) -> Result<()> {
        let seed = self
            .seed
            .as_ref()
            .expect("a seat that leads holds the log's seed");
        let (key, hooks) = (seed.endpoint_key(), self.admission.clone());
        let endpoint = platform
            .bind(Bound::Log, self.relay.clone(), move |builder| {
                builder.secret_key(key.clone()).hooks(hooks.clone())
            })
            .await
            .context("failed to bind the log's endpoint")?;
        let router = Router::builder(endpoint).accept(admission::ALPN, self.admission.clone());
        let router = self.server.route(router).spawn();
        *self.router.lock().unwrap_or_else(PoisonError::into_inner) = Some(router);
        leads.send_replace(true);
        info!(mode = ?self.server.mode(), "serving log");
        Ok(())
    }

    /// Completes once the store stops writing after a failed commit.
    pub(crate) async fn closed(&self) {
        self.server.closed().await;
    }

    /// Stops the log's router, when the seat serves the log.
    ///
    /// # Errors
    ///
    /// The router failing to stop.
    pub(crate) async fn shutdown(&self) -> Result<()> {
        let router = self
            .router
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(router) = router {
            router
                .shutdown()
                .await
                .context("failed to stop the log's router")?;
        }
        Ok(())
    }
}

/// The seat as a task of the process: the seat, the platform its log's endpoint binds through,
/// this host, and whether the process leads the log.
pub(crate) struct Seated<P> {
    seat: Arc<Seat>,
    platform: Arc<P>,
    host: Id<identity::Host>,
    leads: watch::Sender<bool>,
}

impl<P> std::fmt::Debug for Seated<P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Seated")
            .field("start", &self.seat.start)
            .finish_non_exhaustive()
    }
}

impl<P> Seated<P> {
    /// Returns the task of `seat`, `host`'s, binding through `platform` and setting `leads`.
    pub(crate) fn new(
        seat: Arc<Seat>,
        platform: Arc<P>,
        host: Id<identity::Host>,
        leads: watch::Sender<bool>,
    ) -> Self {
        Seated {
            seat,
            platform,
            host,
            leads,
        }
    }
}

impl<P: Platform> Task for Seated<P> {
    const NAME: &'static str = "seat";
    const RESTART: Restart = Restart::No;

    /// Runs the seat on `folds` ([`Seat::run`]) until it hands the log over or the store stops
    /// writing.
    ///
    /// # Errors
    ///
    /// What [`Seat::run`] returns, and the store stopping writing.
    async fn run(&mut self, folds: &mut Folds) -> Result<()> {
        let running = self
            .seat
            .run(&*self.platform, folds, self.host, &self.leads);
        tokio::select! {
            ran = running => ran,
            () = self.seat.closed() => bail!("log store stopped writing"),
        }
    }
}

#[cfg(test)]
mod locket;

#[cfg(test)]
mod tests {
    use log::Offset;

    use super::*;

    // Each branch of the rule: an absent store bootstraps; any other store asks the log's id
    // first; opened, follow to the marker then serve; refused, plain; unanswered, a replica
    // waits, an ended holder serves the stream to the named host only, a primary serves.
    #[test]
    fn start_follows_the_rule() {
        let ended = Mode::Ended(Offset::from(7));
        assert_eq!(start(None), Start::Lead);
        for mode in [Mode::Leader, Mode::Replica, ended] {
            assert_eq!(
                start(Some((mode, Asked::Opened))),
                Start::Follow,
                "{mode:?}"
            );
            assert_eq!(
                start(Some((mode, Asked::Refused))),
                Start::Plain,
                "{mode:?}"
            );
        }
        assert_eq!(
            start(Some((Mode::Replica, Asked::Unanswered))),
            Start::Follow
        );
        assert_eq!(start(Some((ended, Asked::Unanswered))), Start::HandOver);
        assert_eq!(start(Some((Mode::Leader, Asked::Unanswered))), Start::Lead);
    }
}
