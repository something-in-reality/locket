//! [`Seat`]: a store host's store of the log, served at the host's own id. The store leads the log
//! or replicates it as [`Server::run`] decides from the records naming a leader; the daemon only
//! opens it, serves it and runs it.

use std::path::Path;

use anyhow::{Result, bail};
use control::admission::Admission;
use identity::{EndpointId, Host, Id};
use log::server::{Role, Server};
use log::{Log, Topic};
use net::Endpoint;
use tokio::sync::watch;

use crate::platform::LOG;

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

    fn follows(&self, principal: &EndpointId) -> bool {
        self.admission.follows(principal)
    }

    fn leader(&self, topic: &Topic, payload: &[u8]) -> Option<EndpointId> {
        self.admission.leader(topic, payload)
    }
}

/// A store host's store of the log.
#[derive(Debug)]
pub(crate) struct Seat {
    server: Server,
}

impl Seat {
    /// Opens the log's store below `state` for `endpoint`'s host, on `machine`
    /// ([`Server::machine`]), admitting as `admission` holds. A store is created as a new log's
    /// only where the host is the first of `stores`; any other host's is created as a replica.
    ///
    /// # Errors
    ///
    /// The store failing to open.
    pub(crate) fn open(
        state: &Path,
        endpoint: &Endpoint,
        stores: &[Id<Host>],
        machine: Option<&str>,
        admission: watch::Receiver<Admission>,
    ) -> Result<Seat> {
        let dir = state.join(LOG);
        let host = endpoint.id();
        if stores.first().map(|first| EndpointId::from(*first)) != Some(host) {
            Server::create_replica(&dir)?;
        }
        let authorizer = Holder { admission, host };
        let server = Server::open(&dir, host, authorizer)?.machine(machine)?;
        Ok(Seat { server })
    }

    /// Returns the store's server, which the host's router serves on `log::ALPN`.
    pub(crate) fn server(&self) -> &Server {
        &self.server
    }

    /// Returns whether the store leads the log.
    pub(crate) fn leads(&self) -> bool {
        self.server.role() == Role::Leader
    }

    /// Returns the client of the log the daemon's tasks use, dialled with `endpoint`: this store
    /// in process, and the leader it names by dialling.
    pub(crate) fn client(&self, endpoint: &Endpoint) -> Log {
        self.server.client(endpoint)
    }

    /// Runs the store's part of the log, dialling `stores` with `endpoint`, until the store fails
    /// or stops writing.
    ///
    /// # Errors
    ///
    /// The store failing, and the store stopping writing.
    pub(crate) async fn run(&self, endpoint: &Endpoint, stores: Vec<Id<Host>>) -> Result<()> {
        tokio::select! {
            ran = self.server.run(endpoint, stores) => match ran? {},
            () = self.server.closed() => bail!("log store stopped writing"),
        }
    }
}
