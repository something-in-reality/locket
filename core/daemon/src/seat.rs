//! [`Seat`]: what a store host's daemon does with the log: leads it, follows it into its own
//! store until its leader ends it there, hands it over, keeps a copy of it, or none of these,
//! dialling the log's id as any other host does.
//!
//! The log is served by the host its newest `Declaration` names first in `store`, whose system
//! carries the log's seed; a host named follows the log into its own store until the leader ends
//! it, then leads it. Where a daemon holding the seed starts is decided once, from the store's
//! mode and how the log's id answers ([`start`]). A leader hands the log over once the host the
//! newest `Declaration` names runs its system ([`control::fold::Ref::successor`]), and the daemon
//! then ends, to start again; a follower leads in the same daemon once it reads the end marker.
//! Every other store host's daemon replicates the log: it follows the log's id into its own store
//! without end, so the leader it reaches after a move is the next one, and the store it holds
//! when it is named makes its follow a short one.

use std::path::Path;
use std::sync::{Mutex, PoisonError};

use anyhow::{Context as _, Result, bail};
use control::Folds;
use control::admission::{self, Admission, Handshake};
use identity::{EndpointId, Host, Id, Seed};
use iroh::protocol::Router;
use log::server::{Asked, Mode, Server};
use log::{Follower, Log, Topic};
use net::Endpoint;
use tokio::sync::watch;
use tracing::{debug, info};

use crate::platform::LOG;
use crate::serve::Binder;
use crate::supervisor::until;

/// Where a daemon that holds the log's seed starts with the log ([`start`]).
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

/// Returns where a daemon that holds the log's seed starts with the log, from `store`: its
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

/// What the log's store on a store host admits: as the newest `Declaration` the admission holds,
/// and the host's own endpoint to read every topic, so the host holding the store folds the
/// `Declaration` it is admitted by.
struct Holder {
    admission: watch::Receiver<Admission>,
    host: EndpointId,
}

impl log::Authorizer for Holder {
    fn appends(&self, principal: &EndpointId, topic: &Topic) -> bool {
        self.admission.appends(principal, topic)
    }

    fn reads(&self, principal: &EndpointId, topic: &Topic) -> bool {
        *principal == self.host || self.admission.reads(principal, topic)
    }

    fn follows(&self, principal: &EndpointId) -> Option<Follower> {
        self.admission.follows(principal)
    }
}

/// The log's seat on a store host: the log's store, its id, the key a host whose system carries
/// it leads with, where the daemon started with it, the host's endpoint, how the log's endpoint
/// binds, the admission it serves, and the router that serves the log while the host leads it.
pub(crate) struct Seat {
    server: Server,
    log: Id<identity::Log>,
    seed: Option<Seed<identity::Log>>,
    start: Start,
    endpoint: Endpoint,
    binder: Binder,
    admission: watch::Sender<Admission>,
    router: Mutex<Option<Router>>,
}

impl std::fmt::Debug for Seat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Seat")
            .field("start", &self.start)
            .finish_non_exhaustive()
    }
}

impl Seat {
    /// Opens the log's store below `state`, admitting as `admission` holds, and decides where the
    /// daemon starts with the log `log`. With the log's `seed`, that is [`start`], asking the
    /// log's id, dialled with `endpoint`, the host's, when there is a store; without it, the
    /// store replicates the log. The store is on `machine`, the machine's identity, given with
    /// the seed ([`Server::machine`]). The log's endpoint binds through `binder`.
    ///
    /// # Errors
    ///
    /// The store failing to open.
    pub(crate) async fn open(
        state: &Path,
        log: Id<identity::Log>,
        (seed, machine): (Option<Seed<identity::Log>>, Option<&str>),
        endpoint: &Endpoint,
        (binder, admission): (Binder, watch::Sender<Admission>),
    ) -> Result<Seat> {
        let dir = state.join(LOG);
        let existed = Server::exists(&dir);
        if seed.is_none() {
            Server::create_replica(&dir)?;
        }
        let authorizer = Holder {
            admission: admission.subscribe(),
            host: endpoint.id(),
        };
        let server = Server::open(&dir, authorizer)?.machine(machine)?;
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
            binder,
            admission,
            router: Mutex::new(None),
        })
    }

    /// Returns whether the daemon leads the log from its start: it leads it or hands it over.
    pub(crate) fn leads(&self) -> bool {
        matches!(self.start, Start::Lead | Start::HandOver)
    }

    /// Returns whether the store only follows the log: it replicates it, and has never led it.
    pub(crate) fn replicates(&self) -> bool {
        self.start == Start::Replicate && self.server.mode() == Mode::Replica
    }

    /// Returns the client of the log the daemon's tasks use, dialled with `endpoint`: the store
    /// in process where the daemon leads or hands over the log, the log's id folded through the
    /// store where it follows to lead, and the log's id where it replicates or does neither.
    pub(crate) fn client(&self, endpoint: &Endpoint) -> Log {
        let dialled = || Log::new(endpoint.clone(), self.log);
        match self.start {
            Start::Lead | Start::HandOver => self.server.client(endpoint),
            Start::Follow => dialled().reading_from(&self.server.client(endpoint)),
            Start::Plain | Start::Replicate => dialled(),
        }
    }

    /// Runs the seat until the daemon ends: a leader serves the log until it has handed it over
    /// ([`Server::hand_over`]) to `host`'s successor once that host runs its system; an ended
    /// store is served until its follower acknowledges the end, or for [`log::ANSWER`] after the
    /// end is sent, when the daemon ends to ask the log's id again; a follower follows the log to
    /// its end marker, serves it, and then acknowledges the marker, so the log's id answers
    /// before the former leader releases it. `leads` holds whether the daemon leads the log.
    /// Returns once the log is handed over; a seat that neither leads nor follows never returns,
    /// nor does one that replicates.
    ///
    /// # Errors
    ///
    /// The log's endpoint failing to bind, the log refusing this host as its follower, the log
    /// ending for a replica, whose host lacks the seed to lead it, and the store failing.
    pub(crate) async fn run(
        &self,
        folds: &mut Folds,
        host: Id<Host>,
        leads: &watch::Sender<bool>,
    ) -> Result<()> {
        let running = async {
            match self.start {
                Start::Plain => std::future::pending().await,
                Start::Replicate => return self.replicate().await,
                Start::HandOver => self.bind(leads).await?,
                Start::Lead => {
                    self.bind(leads).await?;
                    until(folds, None, |folds| folds.successor(host).is_some()).await?;
                }
                Start::Follow => {
                    let ended = self.server.follow(&self.endpoint, self.log).await;
                    let ended = ended.context("failed to follow the log")?;
                    self.bind(leads).await?;
                    ended.acknowledge().await;
                    until(folds, None, |folds| folds.successor(host).is_some()).await?;
                }
            }
            if self.server.hand_over(log::ANSWER).await? {
                info!("handed log over");
            } else {
                info!("successor has not acknowledged the end; restarting to ask the log again");
            }
            Ok(())
        };
        tokio::select! {
            ran = running => ran,
            () = self.server.closed() => bail!("log store stopped writing"),
        }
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

    /// Binds the log's endpoint under its seed's key, serves admission and the log there, and
    /// sets `leads`.
    async fn bind(&self, leads: &watch::Sender<bool>) -> Result<()> {
        let seed = self
            .seed
            .as_ref()
            .expect("a seat that leads holds the log's seed");
        let endpoint = self.binder.builder(seed.endpoint_key());
        let endpoint = endpoint.bind().await;
        let endpoint = endpoint.context("failed to bind the log's endpoint")?;
        let router = endpoint
            .router()
            .accept(admission::ALPN, Handshake::new(self.admission.clone()))
            .accept(log::ALPN, self.server.clone())
            .spawn();
        *self.router.lock().unwrap_or_else(PoisonError::into_inner) = Some(router);
        leads.send_replace(true);
        info!(mode = ?self.server.mode(), "serving log");
        Ok(())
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
