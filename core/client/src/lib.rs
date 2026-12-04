//! A unit's place in the locket: what a unit's program links.
//!
//! A unit is a systemd service of a host that joins the locket under its own key, with the grant
//! the newest `Declaration` gives it. Its program connects a [`Client`] from the credential its
//! host places as the systemd credential `locket` ([`Client::from_systemd`]), serving the
//! protocols it accepts ([`Builder::accept`]), then uses the log's tables ([`Client::log`]) and
//! the blob store ([`Client::blobs`]).
//!
//! The client folds the `declaration` topic itself. From the newest `Declaration` it keeps the
//! topology current ([`Client::topology`]) and the admission its endpoint asks of each
//! connection: any peer reaches the admission handshake, by which an operator is admitted; a
//! principal fetches the unit's blobs; and a principal reaches a protocol the unit accepts only
//! where the unit's grant serves it.
//!
//! The unit's blob store is in memory, or on disk in a directory the unit names
//! ([`Builder::blobs`]). A unit names content it adds by an entry of a topic of its prefix with
//! the segment `blobs`, its value a [`blob::Content`]; each store host keeps what the entry names
//! and pulls it from the unit, which holds it meanwhile ([`blob::Store::keep_unnamed`]). Content
//! the unit fetches comes from the topology's providers ([`control::Topology::providers`]).
//!
//! # Removal
//!
//! A unit the newest `Declaration` no longer names is no principal: the log refuses its next
//! request ([`log::Error::Refused`]) and each endpoint of the locket its next connection.
//! [`Client::closed`] completes once the client's own fold sees it, so a unit's `main` ends by
//! awaiting it.
//!
//! The crates a unit is written against are re-exported, so a module's `Cargo.toml` names
//! `client` alone.
//!
//! # Examples
//!
//! A unit serving HTTP to the locket and keeping a table of its prefix:
//!
//! ```no_run
//! use client::{Bytes, Client, ProtocolHandler, net::Alpn};
//!
//! # async fn run(http: impl ProtocolHandler) -> Result<(), Box<dyn std::error::Error>> {
//! let client = Client::from_systemd()?
//!     .accept(Alpn::from_static("locket/http/1"), http)
//!     .connect()
//!     .await?;
//! let notes = client.log().table("site/notes".parse()?).await?;
//! notes.set("page", Bytes::from_static(b"one")).await?;
//! client.closed().await;
//! # Ok(())
//! # }
//! ```

mod error;
#[cfg(feature = "test-utils")]
pub mod test_utils;

use std::path::PathBuf;

use control::admission::{self, Admission, Handshake};
use control::{Declaration, Declarations, Topology};
use identity::{Credential, EndpointId, Id, Unit};
use iroh::protocol::{DynProtocolHandler, Router};
use log::Log;
use net::{Admit, Alpn, Endpoint};
use tokio::sync::watch;

pub use bytes::Bytes;
pub use error::{Error, Result};
pub use iroh::endpoint::Connection;
pub use iroh::protocol::{AcceptError, ProtocolHandler};
pub use {blob, control, identity, log, net};

/// A unit's place in the locket: its endpoint serving the protocols it accepts, the log, its
/// blob store, and the topology of the newest `Declaration`, kept current. Clones share it; the
/// last to drop stops serving.
#[derive(Debug, Clone)]
pub struct Client {
    id: Id<Unit>,
    endpoint: Endpoint,
    /// The router serving the unit's protocols, held until the last clone drops.
    _router: Router,
    log: Log,
    blobs: blob::Store,
    topology: watch::Receiver<Topology>,
    admission: watch::Receiver<Admission>,
}

impl Client {
    /// Returns the builder of the client of the unit whose credential systemd passes: the
    /// credential `locket` in `$CREDENTIALS_DIRECTORY`.
    ///
    /// # Errors
    ///
    /// [`Error::Credentials`] if `$CREDENTIALS_DIRECTORY` is unset, and [`Error::Credential`] if
    /// the credential cannot be read.
    pub fn from_systemd() -> Result<Builder> {
        let directory = std::env::var_os("CREDENTIALS_DIRECTORY").ok_or(Error::Credentials)?;
        let path = PathBuf::from(directory).join(Credential::<Unit>::NAME);
        let credential = Credential::read(path).map_err(Error::Credential)?;
        Ok(Client::builder(credential))
    }

    /// Returns the builder of the client of the unit `credential` is of.
    pub fn builder(credential: Credential<Unit>) -> Builder {
        Builder {
            credential,
            protocols: Vec::new(),
            blobs: None,
            #[cfg(feature = "test-utils")]
            loopback: None,
        }
    }

    /// Returns the unit's id.
    #[must_use]
    pub fn id(&self) -> Id<Unit> {
        self.id
    }

    /// Returns the hosts and units of the newest `Declaration`, kept current.
    #[must_use]
    pub fn topology(&self) -> watch::Receiver<Topology> {
        self.topology.clone()
    }

    /// Returns who the locket admits, by the newest `Declaration` and the operators the unit's
    /// admission handshake holds, kept current.
    #[must_use]
    pub fn admission(&self) -> watch::Receiver<Admission> {
        self.admission.clone()
    }

    /// Returns the log: a topic's table ([`Log::table`]), and a batch across topics
    /// ([`Log::writer`]).
    #[must_use]
    pub fn log(&self) -> &Log {
        &self.log
    }

    /// Returns the unit's blob store: content added to it, which an entry of the unit's names for
    /// the store hosts to keep ([`blob::Kept`]), and content fetched into it.
    #[must_use]
    pub fn blobs(&self) -> &blob::Store {
        &self.blobs
    }

    /// Returns the unit's endpoint, to dial a principal.
    #[must_use]
    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Completes once the newest `Declaration` no longer names the unit, or the client's fold
    /// of the `declaration` topic ends, as once the log refuses the unit's read.
    pub async fn closed(&self) {
        let unit = EndpointId::from(self.id);
        let mut topology = self.topology.clone();
        // The fold's end is the unit's end too: an error here is the completion.
        topology
            .wait_for(|topology| topology.unit(&unit).is_none())
            .await
            .ok();
    }
}

/// The builder of a [`Client`]: the unit's credential and the protocols it serves.
#[must_use]
#[derive(Debug)]
pub struct Builder {
    credential: Credential<Unit>,
    protocols: Vec<(Alpn, Box<dyn DynProtocolHandler>)>,
    blobs: Option<PathBuf>,
    #[cfg(feature = "test-utils")]
    loopback: Option<net::Loopback>,
}

impl Builder {
    /// Returns the unit's credential.
    #[must_use]
    pub fn credential(&self) -> &Credential<Unit> {
        &self.credential
    }

    /// Serves `handler` on `alpn` on the unit's router ([`Endpoint::router`]), to the locket's
    /// principals where the unit's grant serves `alpn`.
    pub fn accept(mut self, alpn: Alpn, handler: impl ProtocolHandler) -> Builder {
        self.protocols.push((alpn, handler.into()));
        self
    }

    /// Keeps the unit's blob store on disk in `dir` ([`blob::Store::open`]), whose collector
    /// takes what no tag of the unit keeps, in place of memory.
    pub fn blobs(self, dir: impl Into<PathBuf>) -> Builder {
        Builder {
            blobs: Some(dir.into()),
            ..self
        }
    }

    /// Binds on `network` alone, as [`net::Builder::loopback`] does.
    #[cfg(feature = "test-utils")]
    pub fn loopback(self, network: &net::Loopback) -> Builder {
        Builder {
            loopback: Some(network.clone()),
            ..self
        }
    }

    /// Binds the unit's endpoint, folds the `declaration` topic, and serves the unit's
    /// protocols.
    ///
    /// # Errors
    ///
    /// - [`Error::Bind`] if the endpoint cannot bind.
    /// - [`Error::Blobs`] if the blob store on disk cannot be opened.
    /// - [`Error::Undeclared`] if the newest `Declaration` does not name the unit, as the log's
    ///   endpoint refusing it tells at once.
    /// - [`Error::Log`] if the log refuses the fold otherwise, or does not answer.
    pub async fn connect(self) -> Result<Client> {
        let id = self.credential.seed().id();
        let (admission, admitted) = watch::channel(Admission::new(self.credential.locket()));
        let admit = Served {
            unit: id,
            admission: admitted,
        };
        let endpoint = Endpoint::builder(&self.credential).admit(admit);
        #[cfg(feature = "test-utils")]
        let endpoint = match &self.loopback {
            Some(network) => endpoint.loopback(network),
            None => endpoint,
        };
        let endpoint = endpoint.bind().await.map_err(Error::Bind)?;
        let log = Log::new(endpoint.clone(), self.credential.stores().iter().copied());
        let declarations = log.fold(Declaration::newest).await;
        let mut declarations = declarations.map_err(|error| match error {
            log::Error::Net(net::Error::Refused { .. }) => Error::Undeclared { unit: id },
            error => Error::Log(error),
        })?;
        let topology = {
            let newest = declarations.borrow_and_update();
            let declared = newest.as_ref().map(|record| &record.payload);
            let declared = declared
                .filter(|declared| declared.topology().unit(&id.into()).is_some())
                .ok_or(Error::Undeclared { unit: id })?;
            admission.send_modify(|admission| admission.declare(declared));
            declared.topology().clone()
        };
        let (topology, receiver) = watch::channel(topology);
        let current = admission.subscribe();
        tokio::spawn(follow(declarations, admission.clone(), topology));
        let blobs = match &self.blobs {
            Some(dir) => blob::Store::open(dir, &endpoint)
                .await
                .map_err(Error::Blobs)?,
            None => blob::Store::memory(&endpoint),
        };
        let router = endpoint
            .router()
            .accept(admission::ALPN, Handshake::new(admission))
            .accept(blob::ALPN, blobs.clone());
        let protocols = self.protocols.into_iter();
        let router = protocols.fold(router, |router, (alpn, handler)| {
            router.accept(alpn, handler)
        });
        Ok(Client {
            id,
            endpoint,
            _router: router.spawn(),
            log,
            blobs,
            topology: receiver,
            admission: current,
        })
    }
}

/// Takes each newest `Declaration` of `declarations` into `admission` and `topology`, until the
/// fold ends or no receiver of `topology` remains.
async fn follow(
    mut declarations: Declarations,
    admission: watch::Sender<Admission>,
    topology: watch::Sender<Topology>,
) {
    loop {
        let changed = tokio::select! {
            () = topology.closed() => return,
            changed = declarations.changed() => changed,
        };
        if changed.is_err() {
            return;
        }
        if let Some(record) = &*declarations.borrow_and_update() {
            admission.send_modify(|admission| admission.declare(&record.payload));
            topology.send_replace(record.payload.topology().clone());
        }
    }
}

/// What a unit's endpoint admits, by the newest `Declaration`: any peer to the admission
/// handshake, a principal to the unit's blobs, and a principal to a protocol the unit's grant
/// serves.
#[derive(Debug)]
struct Served {
    unit: Id<Unit>,
    admission: watch::Receiver<Admission>,
}

impl Admit for Served {
    fn admits(&self, peer: &EndpointId, alpn: &Alpn) -> bool {
        let admission = self.admission.borrow();
        *alpn == admission::ALPN
            || (*alpn == blob::ALPN && admission.fetches(peer))
            || admission.serves(self.unit, peer, alpn)
    }
}
