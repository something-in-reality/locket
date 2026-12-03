//! Admission: who reaches a host's endpoint, and who may do what there.
//!
//! A host admits the hosts the newest `Declaration`'s topology names, and each `locket` process
//! the locket's key signed. On [`ALPN`], which a host accepts from any endpoint, a process sends
//! the locket key's signature over its endpoint id; the host admits the endpoint while that
//! connection stays open. [`Admission`] is the host's half, [`Client`] the process's.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use identity::{EndpointId, Id, Locket, Name, Report, Seed, Signature};
use iroh::endpoint::{
    AfterHandshakeOutcome, BeforeConnectOutcome, BindError, Builder, Connection, EndpointHooks,
    Side, VarInt,
};
use iroh::protocol::{AcceptError, ProtocolHandler};
use iroh::{Endpoint, EndpointAddr, SecretKey};
use log::Follower;
use tracing::debug;

use crate::fold::{Folds, Ref};
use crate::topology::{Role, Topology, Writers};

/// The ALPN of the admission protocol.
pub const ALPN: &[u8] = b"locket/admission/0";

/// The application error code of a connection a hook closes because its endpoint is not admitted.
const NOT_ADMITTED: VarInt = VarInt::from_u32(1);

/// The application error code of an admission connection whose signature fails to verify.
const REFUSED: VarInt = VarInt::from_u32(2);

/// The application error code of an admission connection that presents no signature within
/// [`PRESENT`].
const TIMED_OUT: VarInt = VarInt::from_u32(3);

/// The application error code of an admission connection opened past the bounds on unsigned
/// connections.
const BUSY: VarInt = VarInt::from_u32(4);

/// The byte a host answers a verified signature with.
const ADMITTED: u8 = 1;

/// The longest an admission connection takes to present its signature.
const PRESENT: Duration = Duration::from_secs(5);

/// The most unsigned admission connections one endpoint holds open.
const UNSIGNED_PER_ENDPOINT: usize = 4;

/// The most unsigned admission connections a host holds open.
const UNSIGNED: usize = 256;

/// Open admission connections, counted by their endpoint.
type Connections = Arc<Mutex<BTreeMap<EndpointId, usize>>>;

/// A host's admission: the one answer to who may do what on the host.
///
/// It is the endpoint's [`EndpointHooks`], which admit an endpoint (`Admission::admits`), and the
/// [`ProtocolHandler`] of [`ALPN`]. The log's server asks it whether an author writes a topic
/// ([`Admission::writes`]) and whether an endpoint follows the log ([`Admission::follows`]).
/// Clones share one state.
///
/// Until the folds hold a `Declaration`, the host admits signed processes alone.
///
/// Any endpoint may open an admission connection, so the host bounds unsigned ones as a QUIC
/// server bounds its handshakes: each has five seconds to present a signature, one endpoint holds
/// 4 open, and the host 256.
///
/// # Examples
///
/// The host's endpoint, its hook and its admission protocol:
///
/// ```no_run
/// use identity::{Locket, Id};
/// use iroh::Endpoint;
/// use iroh::protocol::Router;
/// use protocol::Relay;
/// use protocol::admission::{self, Admission};
///
/// # async fn serve(locket: Id<Locket>) -> Result<Router, Box<dyn std::error::Error>> {
/// let admission = Admission::new(locket);
/// let endpoint = Endpoint::builder(Relay::default())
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
    locket: Id<Locket>,
    folds: OnceLock<Folds>,
    signed: Connections,
    unsigned: Connections,
}

impl Admission {
    /// Returns the admission of a host of the locket `locket`.
    #[must_use]
    pub fn new(locket: Id<Locket>) -> Self {
        Admission(Arc::new(State {
            locket,
            folds: OnceLock::new(),
            signed: Connections::default(),
            unsigned: Connections::default(),
        }))
    }

    /// Sets the log's folds, whose newest `Declaration` then decides which hosts are admitted and
    /// who writes a host's own records.
    ///
    /// # Panics
    ///
    /// Panics if the folds are already set.
    pub fn set_folds(&self, folds: Folds) {
        assert!(self.0.folds.set(folds).is_ok(), "the folds are set once");
    }

    /// Returns whether the host admits `endpoint`: a host of the newest `Declaration`'s topology,
    /// or a signed process.
    #[must_use]
    pub(crate) fn admits(&self, endpoint: &EndpointId) -> bool {
        self.is_signed(endpoint)
            || self.topology(|topology| topology.is_some_and(|t| t.host(endpoint).is_some()))
    }

    /// Returns whether `author` writes `topic`.
    ///
    /// The hosts `Writers::of` names write a host's own records; a signed process writes every
    /// other topic.
    #[must_use]
    pub fn writes(&self, author: &EndpointId, topic: &str) -> bool {
        self.topology(|topology| {
            let host = topology.and_then(|t| Some((t, t.host(author)?)));
            match Writers::of(topic) {
                Some(Writers::Role(role)) => host.is_some_and(|(t, host)| t.holds(host, role)),
                Some(Writers::Hosts) => host.is_some(),
                None => self.is_signed(author),
            }
        })
    }

    /// Returns the name of the host `endpoint` is in the newest `Declaration`, if it is one.
    #[must_use]
    pub fn host(&self, endpoint: &EndpointId) -> Option<Name> {
        self.topology(|topology| {
            let topology = topology?;
            topology.name(topology.host(endpoint)?).cloned()
        })
    }

    /// Returns how `endpoint` follows the log, if it does: as its successor, the host the newest
    /// `Declaration` names for the log, or as a replica, each other store host.
    #[must_use]
    pub fn follows(&self, endpoint: &EndpointId) -> Option<Follower> {
        self.topology(|topology| {
            let topology = topology?;
            let host = topology.host(endpoint)?;
            if topology.hosts().get(topology.roles().log()) == Some(&host) {
                Some(Follower::Successor)
            } else {
                topology
                    .holds(host, Role::Object)
                    .then_some(Follower::Replica)
            }
        })
    }

    /// Returns whether `endpoint` is a signed `locket` process with an open admission
    /// connection.
    #[must_use]
    fn is_signed(&self, endpoint: &EndpointId) -> bool {
        lock(&self.0.signed).contains_key(endpoint)
    }

    /// Returns `f` of the newest `Declaration`'s topology, or of `None` before there is one.
    fn topology<T>(&self, f: impl FnOnce(Option<&Topology>) -> T) -> T {
        let folds = self.0.folds.get().map(Folds::borrow);
        let declaration = folds.as_ref().and_then(Ref::declaration);
        f(declaration.map(|declaration| declaration.payload.topology()))
    }
}

impl EndpointHooks for Admission {
    /// Accepts a connection on [`ALPN`], and any other as `admit` does with
    /// `Admission::admits`.
    async fn after_handshake(&self, connection: &Connection) -> AfterHandshakeOutcome {
        admit(connection, |remote| {
            connection.alpn() == ALPN || self.admits(remote)
        })
    }
}

impl ProtocolHandler for Admission {
    /// Verifies the remote's signature over its endpoint id and holds the endpoint as signed
    /// until the connection closes.
    ///
    /// Closes a connection whose signature fails to verify or takes longer than five seconds, or
    /// that is opened past the bounds on unsigned connections.
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let remote = connection.remote_id();
        let Some(unsigned) = Guard::within(&self.0.unsigned, remote) else {
            debug!(%remote, "closing an admission connection past the bounds on unsigned ones");
            connection.close(BUSY, b"too many connections without a signature");
            return Ok(());
        };
        let presented = async {
            let (send, mut recv) = connection.accept_bi().await?;
            let bytes = recv
                .read_to_end(Signature::LENGTH)
                .await
                .map_err(AcceptError::from_err)?;
            Ok::<_, AcceptError>((send, bytes))
        };
        let Ok(presented) = tokio::time::timeout(PRESENT, presented).await else {
            debug!(%remote, "closing an admission connection that presented no signature");
            connection.close(TIMED_OUT, b"no signature presented");
            return Ok(());
        };
        let (mut send, bytes) = presented?;
        let verified = <[u8; Signature::LENGTH]>::try_from(bytes.as_slice()).is_ok_and(|bytes| {
            let signature = Signature::from_bytes(&bytes);
            self.0.locket.verify(&remote, &signature).is_ok()
        });
        if !verified {
            debug!(%remote, "refusing a signature that fails to verify");
            connection.close(REFUSED, b"the signature fails to verify");
            return Ok(());
        }
        let _signed = Guard::new(&self.0.signed, remote);
        drop(unsigned);
        send.write_all(&[ADMITTED])
            .await
            .map_err(AcceptError::from_err)?;
        send.finish()?;
        debug!(%remote, "admitted a signed process");
        connection.closed().await;
        Ok(())
    }
}

/// The guard of one open admission connection, counted among `connections` while it lives.
struct Guard {
    connections: Connections,
    endpoint: EndpointId,
}

impl Guard {
    /// Counts one more open admission connection of `endpoint` among `connections`.
    fn new(connections: &Connections, endpoint: EndpointId) -> Self {
        *lock(connections).entry(endpoint).or_default() += 1;
        Guard {
            connections: Arc::clone(connections),
            endpoint,
        }
    }

    /// Counts one more unsigned connection of `endpoint` among `unsigned`, or returns `None` if
    /// `endpoint` holds [`UNSIGNED_PER_ENDPOINT`] or the host [`UNSIGNED`].
    fn within(unsigned: &Connections, endpoint: EndpointId) -> Option<Self> {
        let mut counts = lock(unsigned);
        let held = counts.get(&endpoint).copied().unwrap_or_default();
        if held >= UNSIGNED_PER_ENDPOINT || counts.values().sum::<usize>() >= UNSIGNED {
            return None;
        }
        counts.insert(endpoint, held + 1);
        Some(Guard {
            connections: Arc::clone(unsigned),
            endpoint,
        })
    }
}

impl Drop for Guard {
    /// Counts one fewer, removing the endpoint at zero.
    fn drop(&mut self) {
        let mut connections = lock(&self.connections);
        if let Some(count) = connections.get_mut(&self.endpoint) {
            *count -= 1;
            if *count == 0 {
                connections.remove(&self.endpoint);
            }
        }
    }
}

/// A `locket` process's endpoint, bound under a fresh key, admitted by each host it connects to.
///
/// Before connecting to a host, its outgoing hook presents the signature on [`ALPN`] unless an
/// admission connection to that host is open, so it presents again after the host's process
/// restarts. Its incoming hook accepts the hosts it was bound with, so a blob store can fetch from
/// it. Dropping the client stops it presenting.
///
/// # Examples
///
/// ```no_run
/// use std::collections::BTreeSet;
///
/// use identity::{Locket, EndpointId, Seed};
/// use iroh::Endpoint;
/// use protocol::Relay;
/// use protocol::admission::Client;
///
/// # async fn reach(locket: &Seed<Locket>, hosts: BTreeSet<EndpointId>, host: EndpointId)
/// # -> Result<(), Box<dyn std::error::Error>> {
/// let client = Client::bind(Endpoint::builder(Relay::default()), locket, hosts).await?;
/// let connection = client.endpoint().connect(host, log::ALPNS[0]).await?;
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
struct Hooks(Arc<Shared>);

/// What the clones of a [`Client`]'s hooks share.
struct Shared {
    signature: Signature,
    hosts: BTreeSet<EndpointId>,
    endpoint: Mutex<Option<Endpoint>>,
    admissions: Mutex<BTreeMap<EndpointId, Arc<tokio::sync::Mutex<Option<Connection>>>>>,
}

impl fmt::Debug for Shared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Shared")
            .field("hosts", &self.hosts)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Binds `builder` under a fresh key whose endpoint id `locket` signs, admitting `hosts`.
    ///
    /// # Errors
    ///
    /// The error of binding the endpoint.
    pub async fn bind(
        builder: Builder,
        locket: &Seed<Locket>,
        hosts: impl IntoIterator<Item = EndpointId>,
    ) -> Result<Client, BindError> {
        let key = SecretKey::generate();
        let hooks = Hooks(Arc::new(Shared {
            signature: locket.sign(&key.public()),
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

impl Shared {
    /// Returns whether this endpoint holds an open admission connection to `host`, opening one
    /// if it holds none.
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

    /// Opens an admission connection to `host`, presents the signature, and returns the
    /// connection once the host admits this endpoint.
    async fn present(&self, endpoint: &Endpoint, host: EndpointId) -> Option<Connection> {
        let presented = async {
            let connection = endpoint.connect(host, ALPN).await?;
            let (mut send, mut recv) = connection.open_bi().await?;
            send.write_all(&self.signature.to_bytes()).await?;
            send.finish()?;
            let answer = recv.read_to_end(1).await?;
            if answer == [ADMITTED] {
                Ok::<_, Box<dyn std::error::Error + Send + Sync>>(connection)
            } else {
                Err(format!("the host did not admit this endpoint: answered {answer:?}").into())
            }
        };
        presented
            .await
            .inspect_err(|error| debug!(%host, error = %Report::new(&**error), "presenting the locket key's signature"))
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

    /// Accepts a connection as [`admit`] does with the hosts it was bound with.
    async fn after_handshake(&self, connection: &Connection) -> AfterHandshakeOutcome {
        admit(connection, |remote| self.0.hosts.contains(remote))
    }
}

/// Returns what an endpoint's hook does with `connection` after its handshake: accepts it if this
/// endpoint opened it or `admits` the remote, and closes it as [`NOT_ADMITTED`] otherwise.
fn admit(
    connection: &Connection,
    admits: impl FnOnce(&EndpointId) -> bool,
) -> AfterHandshakeOutcome {
    let remote = connection.remote_id();
    if connection.side() == Side::Client || admits(&remote) {
        return AfterHandshakeOutcome::Accept;
    }
    debug!(%remote, "closing a connection from an endpoint not admitted");
    AfterHandshakeOutcome::Reject {
        error_code: NOT_ADMITTED,
        reason: b"not admitted".to_vec(),
    }
}

/// Locks `mutex`, recovering its value from a poisoned lock: each value here is replaced whole.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn endpoint(index: u16) -> EndpointId {
        let mut seed = [0; 32];
        seed[..2].copy_from_slice(&index.to_be_bytes());
        SecretKey::from_bytes(&seed).public()
    }

    // The host holds 256 unsigned connections and refuses the next from any endpoint, until one
    // of them closes; one endpoint holds 4.
    #[test]
    fn unsigned_connections_are_bounded_in_total_and_per_endpoint() {
        let unsigned = Connections::default();
        let mut held: Vec<Guard> = (0..64)
            .flat_map(|index| [index; UNSIGNED_PER_ENDPOINT])
            .map(|index| Guard::within(&unsigned, endpoint(index)).expect("within the bounds"))
            .collect();
        assert_eq!(held.len(), UNSIGNED);
        assert!(
            Guard::within(&unsigned, endpoint(64)).is_none(),
            "the total"
        );
        held.pop();
        assert!(Guard::within(&unsigned, endpoint(64)).is_some());

        let unsigned = Connections::default();
        let _held: Vec<Guard> = (0..UNSIGNED_PER_ENDPOINT)
            .map(|_| Guard::within(&unsigned, endpoint(0)).expect("within the bounds"))
            .collect();
        assert!(
            Guard::within(&unsigned, endpoint(0)).is_none(),
            "one endpoint"
        );
        assert!(Guard::within(&unsigned, endpoint(1)).is_some());
    }
}
