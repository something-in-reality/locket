//! Admission: who reaches a host's endpoint, and who may do what there.
//!
//! A host admits two kinds of endpoint. It admits a host the newest `Declaration`'s topology
//! names, and a `belmont` process the cluster's key signed: on [`ALPN`], which a host accepts
//! from any endpoint, the process sends the cluster key's signature over its own endpoint id, and
//! the host admits the endpoint while that connection stays open. [`Admission`] is the host's
//! half, and [`Client`] the process's.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use identity::{Cluster, EndpointId, Id, Seed, Signature};
use iroh::endpoint::{
    AfterHandshakeOutcome, BeforeConnectOutcome, BindError, Builder, Connection, EndpointHooks,
    Side, VarInt,
};
use iroh::protocol::{AcceptError, ProtocolHandler};
use iroh::{Endpoint, EndpointAddr, SecretKey};
use log::{Payload as _, Record};
use tokio::sync::watch;
use tracing::debug;

use crate::record::Declaration;
use crate::topology::Topology;

/// The ALPN of the admission protocol.
pub const ALPN: &[u8] = b"belmont/admission/0";

/// The application error code of a connection a hook closes: its endpoint is outside the admitted
/// endpoints.
const NOT_ADMITTED: VarInt = VarInt::from_u32(1);

/// The application error code of an admission connection whose signature fails to verify.
const REFUSED: VarInt = VarInt::from_u32(2);

/// The byte a host answers a verified signature with.
const ADMITTED: u8 = 1;

/// The newest `Declaration`, as the declaration fold holds it.
type Declarations = watch::Receiver<Option<Record<Declaration>>>;

/// A host's admission: the cluster's id, the newest `Declaration` once the fold of its topic is
/// set, and the endpoints whose signature the host holds, each with its count of open admission
/// connections.
///
/// It answers every question of who may do what on the host: the endpoint's hook admits an
/// endpoint ([`Admission::admits`]), the log's service asks whether an author writes a topic
/// ([`Admission::writes`]), and exec whether a caller is a signed process
/// ([`Admission::is_signed`]). It is the endpoint's [`EndpointHooks`] and the
/// [`ProtocolHandler`] of [`ALPN`]. Clones share one state.
///
/// Before the declaration fold is set, and while it holds no `Declaration`, the host admits
/// signed processes alone, and only `declaration` is written.
///
/// # Examples
///
/// The host's endpoint, its hook and its admission protocol:
///
/// ```no_run
/// use identity::{Cluster, Id};
/// use iroh::Endpoint;
/// use iroh::endpoint::presets;
/// use iroh::protocol::Router;
/// use protocol::admission::{self, Admission};
///
/// # async fn serve(cluster: Id<Cluster>) -> Result<Router, Box<dyn std::error::Error>> {
/// let admission = Admission::new(cluster);
/// let endpoint = Endpoint::builder(presets::N0)
///     .hooks(admission.clone())
///     .bind()
///     .await?;
/// Ok(Router::builder(endpoint).accept(admission::ALPN, admission).spawn())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Admission(Arc<State>);

/// What an [`Admission`] holds.
#[derive(Debug)]
struct State {
    cluster: Id<Cluster>,
    declarations: OnceLock<Declarations>,
    signed: Mutex<BTreeMap<EndpointId, usize>>,
}

impl Admission {
    /// Returns the admission of a host of the cluster `cluster`, which admits signed processes
    /// alone until its declaration fold is set.
    #[must_use]
    pub fn new(cluster: Id<Cluster>) -> Self {
        Admission(Arc::new(State {
            cluster,
            declarations: OnceLock::new(),
            signed: Mutex::default(),
        }))
    }

    /// Sets the fold of the `declaration` topic to its newest record, whose topology then decides
    /// which hosts are admitted and who writes each host's topic.
    ///
    /// # Panics
    ///
    /// Panics when the fold is already set.
    pub fn set_declarations(&self, declarations: watch::Receiver<Option<Record<Declaration>>>) {
        assert!(
            self.0.declarations.set(declarations).is_ok(),
            "the declaration fold is set once"
        );
    }

    /// Returns whether the host admits `endpoint`: a host of the newest `Declaration`'s topology,
    /// or a signed process.
    #[must_use]
    pub fn admits(&self, endpoint: &EndpointId) -> bool {
        self.is_signed(endpoint) || self.topology(|topology| topology.name(endpoint).is_some())
    }

    /// Returns whether `author` writes `topic`: `declaration` is written by a signed process, and
    /// every other topic by the hosts the newest `Declaration`'s topology names as its writers.
    #[must_use]
    pub fn writes(&self, author: &EndpointId, topic: &str) -> bool {
        if topic == Declaration::TOPIC {
            self.is_signed(author)
        } else {
            self.topology(|topology| topology.writes(author, topic))
        }
    }

    /// Returns whether `endpoint` is a `belmont` process the cluster's key signed, whose admission
    /// connection is open.
    #[must_use]
    pub fn is_signed(&self, endpoint: &EndpointId) -> bool {
        self.signed().contains_key(endpoint)
    }

    /// Returns `f` of the newest `Declaration`'s topology, or `false` before the host has read
    /// one.
    fn topology(&self, f: impl FnOnce(&Topology) -> bool) -> bool {
        self.0.declarations.get().is_some_and(|declarations| {
            declarations
                .borrow()
                .as_ref()
                .is_some_and(|declaration| f(&declaration.payload.topology))
        })
    }

    /// Returns the signed endpoints, locked.
    fn signed(&self) -> MutexGuard<'_, BTreeMap<EndpointId, usize>> {
        lock(&self.0.signed)
    }
}

impl EndpointHooks for Admission {
    /// Accepts a connection this endpoint opens, a connection on [`ALPN`], and a connection from
    /// an endpoint [`Admission::admits`]; closes every other.
    async fn after_handshake(&self, connection: &Connection) -> AfterHandshakeOutcome {
        let remote = connection.remote_id();
        if connection.side() == Side::Client || connection.alpn() == ALPN || self.admits(&remote) {
            return AfterHandshakeOutcome::Accept;
        }
        debug!(%remote, "closing a connection from an endpoint the host does not admit");
        AfterHandshakeOutcome::Reject {
            error_code: NOT_ADMITTED,
            reason: b"not admitted".to_vec(),
        }
    }
}

impl ProtocolHandler for Admission {
    /// Reads the signature the remote endpoint sends, verifies it against the cluster's id over
    /// the remote's endpoint id, and holds the endpoint as signed until the connection closes. A
    /// signature that fails to verify closes the connection.
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let remote = connection.remote_id();
        let (mut send, mut recv) = connection.accept_bi().await?;
        let bytes = recv
            .read_to_end(Signature::LENGTH)
            .await
            .map_err(AcceptError::from_err)?;
        let verified = <[u8; Signature::LENGTH]>::try_from(bytes.as_slice()).is_ok_and(|bytes| {
            let signature = Signature::from_bytes(&bytes);
            self.0.cluster.verify(&remote, &signature).is_ok()
        });
        if !verified {
            debug!(%remote, "refusing a signature that fails to verify");
            connection.close(REFUSED, b"the signature fails to verify");
            return Ok(());
        }
        let _held = Held::new(self.clone(), remote);
        send.write_all(&[ADMITTED])
            .await
            .map_err(AcceptError::from_err)?;
        send.finish()?;
        debug!(%remote, "admitted a signed process");
        connection.closed().await;
        Ok(())
    }
}

/// One open admission connection of a signed endpoint, counted while it lives.
struct Held {
    admission: Admission,
    endpoint: EndpointId,
}

impl Held {
    /// Counts one more open admission connection of `endpoint`.
    fn new(admission: Admission, endpoint: EndpointId) -> Self {
        *admission.signed().entry(endpoint).or_default() += 1;
        Held {
            admission,
            endpoint,
        }
    }
}

impl Drop for Held {
    /// Counts one fewer, and drops the endpoint from the signed endpoints at none.
    fn drop(&mut self) {
        let mut signed = self.admission.signed();
        if let Some(count) = signed.get_mut(&self.endpoint) {
            *count -= 1;
            if *count == 0 {
                signed.remove(&self.endpoint);
            }
        }
    }
}

/// A `belmont` process's endpoint: bound under a fresh key, admitted by each host it connects to,
/// and admitting the hosts its declaration names.
///
/// Its outgoing hook presents the cluster key's signature over its endpoint id to a host on
/// [`ALPN`] before the first connection to that host, and again before a connection once the
/// admission connection has closed, as it does when the host's process restarts. Its incoming
/// hook accepts the hosts it was bound with, so a blob store can fetch from it. Dropping the
/// client stops it presenting.
///
/// # Examples
///
/// ```no_run
/// use std::collections::BTreeSet;
///
/// use identity::{Cluster, EndpointId, Seed};
/// use iroh::Endpoint;
/// use iroh::endpoint::presets;
/// use protocol::admission::Client;
///
/// # async fn reach(cluster: &Seed<Cluster>, hosts: BTreeSet<EndpointId>, host: EndpointId)
/// # -> Result<(), Box<dyn std::error::Error>> {
/// let client = Client::bind(Endpoint::builder(presets::N0), cluster, hosts).await?;
/// let connection = client.endpoint().connect(host, log::ALPN).await?;
/// # Ok(())
/// # }
/// ```
pub struct Client {
    endpoint: Endpoint,
    hooks: Hooks,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("endpoint", &self.endpoint.id())
            .finish_non_exhaustive()
    }
}

/// The hooks of a [`Client`]'s endpoint. Clones share one state.
#[derive(Debug, Clone)]
struct Hooks(Arc<Presenter>);

/// What a [`Client`]'s hooks hold: the signature it presents, the hosts it admits, its endpoint
/// while the client lives, and its admission connection to each host it reached.
struct Presenter {
    signature: Signature,
    hosts: BTreeSet<EndpointId>,
    endpoint: Mutex<Option<Endpoint>>,
    admissions: Mutex<BTreeMap<EndpointId, Arc<tokio::sync::Mutex<Option<Connection>>>>>,
}

impl fmt::Debug for Presenter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Presenter")
            .field("hosts", &self.hosts)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Binds `builder` under a fresh key whose endpoint id `cluster` signs, with hooks that
    /// present the signature to each host before connecting to it and admit `hosts`.
    ///
    /// # Errors
    ///
    /// The endpoint failing to bind.
    pub async fn bind(
        builder: Builder,
        cluster: &Seed<Cluster>,
        hosts: impl IntoIterator<Item = EndpointId>,
    ) -> Result<Client, BindError> {
        let key = SecretKey::generate();
        let hooks = Hooks(Arc::new(Presenter {
            signature: cluster.sign(&key.public()),
            hosts: hosts.into_iter().collect(),
            endpoint: Mutex::default(),
            admissions: Mutex::default(),
        }));
        let endpoint = builder.secret_key(key).hooks(hooks.clone()).bind().await?;
        *lock(&hooks.0.endpoint) = Some(endpoint.clone());
        Ok(Client { endpoint, hooks })
    }

    /// Returns the endpoint.
    #[must_use]
    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }
}

impl Drop for Client {
    /// Releases the hooks' endpoint, which the endpoint's own hooks hold.
    fn drop(&mut self) {
        lock(&self.hooks.0.endpoint).take();
    }
}

impl Presenter {
    /// Returns whether this endpoint holds an open admission connection to `host`, presenting
    /// its signature on a new one when it holds none.
    async fn admitted(&self, host: EndpointId) -> bool {
        let slot = Arc::clone(lock(&self.admissions).entry(host).or_default());
        let mut held = slot.lock().await;
        if held
            .as_ref()
            .is_some_and(|connection| connection.close_reason().is_none())
        {
            return true;
        }
        let Some(endpoint) = lock(&self.endpoint).clone() else {
            return false;
        };
        *held = self.present(&endpoint, host).await;
        held.is_some()
    }

    /// Opens an admission connection to `host` and presents the signature, and returns the
    /// connection once the host admits this endpoint.
    async fn present(&self, endpoint: &Endpoint, host: EndpointId) -> Option<Connection> {
        let presented = async {
            let connection = endpoint
                .connect(host, ALPN)
                .await
                .map_err(|e| e.to_string())?;
            let (mut send, mut recv) = connection.open_bi().await.map_err(|e| e.to_string())?;
            send.write_all(&self.signature.to_bytes())
                .await
                .map_err(|e| e.to_string())?;
            send.finish().map_err(|e| e.to_string())?;
            let answer = recv.read_to_end(1).await.map_err(|e| e.to_string())?;
            if answer == [ADMITTED] {
                Ok(connection)
            } else {
                Err(format!(
                    "expected the host to admit this endpoint, found {answer:?}"
                ))
            }
        };
        presented
            .await
            .inspect_err(|error| debug!(%host, %error, "presenting the cluster key's signature"))
            .ok()
    }
}

impl EndpointHooks for Hooks {
    /// Accepts a connection on [`ALPN`] at once, and any other once the host admits this
    /// endpoint.
    async fn before_connect<'a>(
        &'a self,
        remote: &'a EndpointAddr,
        alpn: &'a [u8],
    ) -> BeforeConnectOutcome {
        if alpn == ALPN || self.0.admitted(remote.id).await {
            BeforeConnectOutcome::Accept
        } else {
            BeforeConnectOutcome::Reject
        }
    }

    /// Accepts a connection this endpoint opens, and one from a host it was bound with; closes
    /// every other.
    async fn after_handshake(&self, connection: &Connection) -> AfterHandshakeOutcome {
        if connection.side() == Side::Client || self.0.hosts.contains(&connection.remote_id()) {
            return AfterHandshakeOutcome::Accept;
        }
        AfterHandshakeOutcome::Reject {
            error_code: NOT_ADMITTED,
            reason: b"not admitted".to_vec(),
        }
    }
}

/// Locks `mutex`, recovering its value from a poisoned lock: each value here is replaced whole.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
