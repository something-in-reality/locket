//! Admission: who reaches a host's endpoint, and who may do what there.
//!
//! A host admits two kinds of endpoint. It admits a host the newest `Declaration`'s topology
//! names, and a `belmont` process the cluster's key signed: on [`ALPN`], which a host accepts
//! from any endpoint, the process sends the cluster key's signature over its own endpoint id, and
//! the host admits the endpoint while that connection stays open. A connection that presents no
//! signature is closed after a bound, and the host bounds how many it holds open. [`Admission`]
//! is the host's half, and [`Client`] the process's.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use identity::{Cluster, EndpointId, Id, Seed, Signature};
use iroh::endpoint::{
    AfterHandshakeOutcome, BeforeConnectOutcome, BindError, Builder, Connection, EndpointHooks,
    Side, VarInt,
};
use iroh::protocol::{AcceptError, ProtocolHandler};
use iroh::{Endpoint, EndpointAddr, SecretKey};
use tokio::sync::watch;
use tracing::debug;

use crate::declaration::Declarations;
use crate::topology::{Topology, Writers};

/// The ALPN of the admission protocol.
pub const ALPN: &[u8] = b"belmont/admission/0";

/// The application error code of a connection a hook closes: its endpoint is outside the admitted
/// endpoints.
const NOT_ADMITTED: VarInt = VarInt::from_u32(1);

/// The application error code of an admission connection whose signature fails to verify.
const REFUSED: VarInt = VarInt::from_u32(2);

/// The application error code of an admission connection that presents no signature within
/// [`PRESENT`].
const TIMED_OUT: VarInt = VarInt::from_u32(3);

/// The application error code of an admission connection opened past the bounds on connections
/// that have presented no signature.
const BUSY: VarInt = VarInt::from_u32(4);

/// The byte a host answers a verified signature with.
const ADMITTED: u8 = 1;

/// The longest an admission connection takes to present its signature.
const PRESENT: Duration = Duration::from_secs(5);

/// The most admission connections one endpoint holds open before it presents a signature.
const UNSIGNED_PER_ENDPOINT: usize = 4;

/// The most admission connections a host holds open that have presented no signature.
const UNSIGNED: usize = 256;

/// Open admission connections, counted by their endpoint.
type Connections = Arc<Mutex<BTreeMap<EndpointId, usize>>>;

/// A host's admission: the cluster's id, the newest `Declaration` once the fold of its topic is
/// set, the endpoints whose signature the host holds, each with its count of open admission
/// connections, and the admission connections that have presented no signature.
///
/// It answers every question of who may do what on the host: the endpoint's hook admits an
/// endpoint (`Admission::admits`), the log's service asks whether an author writes a topic
/// ([`Admission::writes`]), and exec whether a caller is a signed process
/// ([`Admission::is_signed`]). It is the endpoint's [`EndpointHooks`] and the
/// [`ProtocolHandler`] of [`ALPN`]. Clones share one state.
///
/// Before the declaration fold is set, and while it holds no `Declaration`, the host admits
/// signed processes alone, which write every topic beyond the hosts' own records.
///
/// Any endpoint opens an admission connection, so the host bounds the ones that have presented
/// no signature, as a QUIC server bounds its handshakes: each has five seconds to present one,
/// one endpoint holds 4 open, and the host 256.
///
/// # Examples
///
/// The host's endpoint, its hook and its admission protocol:
///
/// ```no_run
/// use identity::{Cluster, Id};
/// use iroh::Endpoint;
/// use iroh::protocol::Router;
/// use protocol::Relay;
/// use protocol::admission::{self, Admission};
///
/// # async fn serve(cluster: Id<Cluster>) -> Result<Router, Box<dyn std::error::Error>> {
/// let admission = Admission::new(cluster);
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
    cluster: Id<Cluster>,
    declarations: OnceLock<Declarations>,
    signed: Connections,
    unsigned: Connections,
}

impl Admission {
    /// Returns the admission of a host of the cluster `cluster`, which admits signed processes
    /// alone until its declaration fold is set.
    #[must_use]
    pub fn new(cluster: Id<Cluster>) -> Self {
        Admission(Arc::new(State {
            cluster,
            declarations: OnceLock::new(),
            signed: Connections::default(),
            unsigned: Connections::default(),
        }))
    }

    /// Sets the fold of the `declaration` topic to its newest record, whose topology then decides
    /// which hosts are admitted and who writes each topic.
    ///
    /// # Panics
    ///
    /// Panics when the fold is already set.
    pub fn set_declarations(&self, declarations: Declarations) {
        assert!(
            self.0.declarations.set(declarations).is_ok(),
            "the declaration fold is set once"
        );
    }

    /// Returns whether the host admits `endpoint`: a host of the newest `Declaration`'s topology,
    /// or a signed process.
    #[must_use]
    pub(crate) fn admits(&self, endpoint: &EndpointId) -> bool {
        self.is_signed(endpoint)
            || self.topology(|topology| topology.is_some_and(|t| t.host(endpoint).is_some()))
    }

    /// Returns whether `author` writes `topic`. The topic of a host's own record is written by
    /// the hosts `protocol` fixes; every other topic by a signed process and by the hosts the
    /// newest `Declaration`'s topology states for it.
    #[must_use]
    pub fn writes(&self, author: &EndpointId, topic: &str) -> bool {
        self.topology(|topology| {
            let host = topology.and_then(|t| Some((t, t.host(author)?)));
            match Writers::of(topic) {
                Some(Writers::Role(role)) => host.is_some_and(|(t, host)| t.holds(host, role)),
                Some(Writers::Hosts) => host.is_some(),
                None => {
                    self.is_signed(author) || host.is_some_and(|(t, host)| t.writes(host, topic))
                }
            }
        })
    }

    /// Returns whether `endpoint` is a `belmont` process the cluster's key signed, whose admission
    /// connection is open.
    #[must_use]
    pub fn is_signed(&self, endpoint: &EndpointId) -> bool {
        lock(&self.0.signed).contains_key(endpoint)
    }

    /// Returns `f` of the newest `Declaration`'s topology, or of `None` before the host has read
    /// one.
    fn topology(&self, f: impl FnOnce(Option<&Topology>) -> bool) -> bool {
        let newest = self.0.declarations.get().map(watch::Receiver::borrow);
        let declaration = newest.as_deref().and_then(Option::as_ref);
        f(declaration.map(|declaration| declaration.payload.topology()))
    }
}

impl EndpointHooks for Admission {
    /// Accepts a connection this endpoint opens, a connection on [`ALPN`], and a connection from
    /// an endpoint `Admission::admits`; closes every other.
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
    /// signature that fails to verify closes the connection, as does one that takes longer than
    /// [`PRESENT`] to arrive, and a connection opened past the bounds on unsigned connections.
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
            self.0.cluster.verify(&remote, &signature).is_ok()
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

/// The guard of one open admission connection of an endpoint, counted among `connections` while
/// it lives.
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

    /// Counts one more unsigned connection of `endpoint` among `unsigned`, or returns `None`
    /// when `endpoint` holds [`UNSIGNED_PER_ENDPOINT`] or the host [`UNSIGNED`].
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
    /// Counts one fewer, and drops the endpoint from the connections at none.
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
/// use protocol::Relay;
/// use protocol::admission::Client;
///
/// # async fn reach(cluster: &Seed<Cluster>, hosts: BTreeSet<EndpointId>, host: EndpointId)
/// # -> Result<(), Box<dyn std::error::Error>> {
/// let client = Client::bind(Endpoint::builder(Relay::default()), cluster, hosts).await?;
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
struct Hooks(Arc<Shared>);

/// What the clones of a [`Client`]'s hooks share: the signature it presents, the hosts it admits,
/// its endpoint while the client lives, and its admission connection to each host it reached.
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
        let hooks = Hooks(Arc::new(Shared {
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

impl Shared {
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
