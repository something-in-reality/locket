//! [`Endpoint`], a principal's endpoint in the locket, its [`Builder`], and [`Admit`], which
//! decides who reaches it.

use std::collections::BTreeMap;
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures_util::StreamExt as _;
use futures_util::stream::{self, BoxStream};
use identity::{Credential, EndpointId, Level, RelayUrl, Report, SecretKey, Signature};
use iroh::address_lookup::{self, AddressLookup, EndpointInfo, Item};
use iroh::endpoint::{
    AfterHandshakeOutcome, BeforeConnectOutcome, Connection, ConnectionError, EndpointHooks, Side,
    VarInt, presets,
};
use iroh::protocol::RouterBuilder;
use iroh::{EndpointAddr, RelayConfig, RelayMap, RelayMode, TransportAddr};
use tokio::sync::watch;
use tracing::debug;

use crate::dial::Dialled;
use crate::error::{Error, Result};
use crate::{ANSWER, Alpn};

/// The application error code of a connection an endpoint closes because it does not admit the
/// peer, above the codes irpc reserves (0 to 15).
pub const NOT_ADMITTED: VarInt = VarInt::from_u32(403);

/// The byte a peer answers a verified presentation with.
pub const PRESENTED: u8 = 1;

/// Decides whether a peer may reach a protocol of this endpoint.
///
/// An endpoint asks it of each connection it accepts, once the handshake names the peer and the
/// protocol, and closes a connection it refuses before any handler reads it.
pub trait Admit: Send + Sync + 'static {
    /// Returns whether `peer` may reach this endpoint on `alpn`.
    fn admits(&self, peer: &EndpointId, alpn: &Alpn) -> bool;
}

impl<A: Admit> Admit for watch::Receiver<A> {
    /// Asks the value the receiver holds.
    fn admits(&self, peer: &EndpointId, alpn: &Alpn) -> bool {
        self.borrow().admits(peer, alpn)
    }
}

impl<A: Admit + ?Sized> Admit for Arc<A> {
    fn admits(&self, peer: &EndpointId, alpn: &Alpn) -> bool {
        (**self).admits(peer, alpn)
    }
}

/// A principal's endpoint in the locket: an iroh endpoint under the principal's key, on iroh's n0
/// relays and the locket's relay, admitting its peers as its [`Admit`] decides. Clones share the
/// endpoint.
///
/// The endpoint homes on the fastest of its relays that answers, as iroh chooses. Its address
/// lookup resolves a peer's id to every relay of its own, so a peer is reached whichever of them
/// it homes on; no address is published.
///
/// # Examples
///
/// A host's endpoint serving the log to the peers its admission admits:
///
/// ```no_run
/// use identity::{Credential, Host};
/// use net::{Admit, Endpoint};
///
/// # async fn serve(
/// #     credential: Credential<Host>,
/// #     admission: impl Admit,
/// #     log: impl iroh::protocol::ProtocolHandler,
/// # ) -> net::Result<()> {
/// let endpoint = Endpoint::builder(&credential)
///     .port(net::PORT)
///     .admit(admission)
///     .bind()
///     .await?;
/// let router = endpoint.router().accept(net::Alpn::from_static("locket/log/1"), log).spawn();
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct Endpoint {
    endpoint: iroh::Endpoint,
    hooks: Hooks,
}

impl fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Endpoint")
            .field(&self.endpoint.id())
            .finish()
    }
}

impl Endpoint {
    /// Returns the builder of the endpoint of the principal `credential` is of: its seed's key
    /// and the locket's relay, if the credential states one.
    pub fn builder<L: Level>(credential: &Credential<L>) -> Builder {
        Builder::new(
            credential.seed().endpoint_key(),
            credential.relay().cloned(),
        )
    }

    /// Returns the endpoint's id.
    #[must_use]
    pub fn id(&self) -> EndpointId {
        self.endpoint.id()
    }

    /// Connects to `peer` on `alpn`, waiting no longer than [`ANSWER`].
    ///
    /// The peer admits this endpoint once the handshake has named it, after this side's
    /// handshake completes, so a refusal may instead close the connection returned, with
    /// [`NOT_ADMITTED`].
    ///
    /// # Errors
    ///
    /// A refusal over a presentation an earlier connection made, which an earlier process of the
    /// peer took, presents again and connects once more ([`Endpoint::refused`]).
    ///
    /// # Errors
    ///
    /// - [`Error::Refused`] if the peer has closed the connection as not admitting this endpoint.
    /// - [`Error::Connect`] if the connection fails otherwise.
    /// - [`Error::TimedOut`] if it is not made in time.
    pub async fn connect(&self, peer: EndpointId, alpn: &Alpn) -> Result<Connection> {
        match self.connect_once(peer, alpn).await {
            Err(Error::Refused { .. }) if !self.refused(peer).await => {
                self.connect_once(peer, alpn).await
            }
            connected => connected,
        }
    }

    /// Returns whether `peer`'s refusal of this endpoint, its close with [`NOT_ADMITTED`], is
    /// final. A presentation belongs to the peer's process: one an earlier connection made is
    /// dropped, so the next connection presents again, and the refusal is not final; one made
    /// for the refused connection, or none presenting, makes it final.
    pub async fn refused(&self, peer: EndpointId) -> bool {
        match &self.hooks.0.present {
            Some(present) => !present.stale(peer).await,
            None => true,
        }
    }

    /// Connects to `peer` on `alpn` once, as [`Endpoint::connect`] does.
    async fn connect_once(&self, peer: EndpointId, alpn: &Alpn) -> Result<Connection> {
        let connecting = self.endpoint.connect(peer, alpn.as_bytes());
        let refused = || Error::Refused {
            peer,
            alpn: alpn.clone(),
        };
        match tokio::time::timeout(ANSWER, connecting).await {
            Ok(Ok(connection)) if connection.close_reason().is_some_and(|e| closed_so(&e)) => {
                Err(refused())
            }
            Ok(Ok(connection)) => Ok(connection),
            Ok(Err(source)) if refused_in(&source) => Err(refused()),
            Ok(Err(source)) => Err(Error::Connect {
                peer,
                alpn: alpn.clone(),
                source: Box::new(source),
            }),
            Err(_) => Err(Error::TimedOut {
                peer,
                alpn: alpn.clone(),
                bound: ANSWER,
            }),
        }
    }

    /// Returns the client of the irpc service `S` at `peer` on `alpn`, over a connection made on
    /// its first request and made again once it fails.
    #[must_use]
    pub fn client<S: irpc::Service>(&self, peer: EndpointId, alpn: Alpn) -> irpc::Client<S> {
        irpc::Client::boxed(Dialled::new(self.clone(), peer, alpn))
    }

    /// Returns the builder of the router that serves this endpoint's protocols, as
    /// [`iroh::protocol::Router`] serves them, each to the peers the endpoint admits.
    #[must_use]
    pub fn router(&self) -> RouterBuilder {
        iroh::protocol::Router::builder(self.endpoint.clone())
    }

    /// Returns the iroh endpoint, for a protocol that dials from it, as iroh-blobs' downloader.
    #[must_use]
    pub fn get_ref(&self) -> &iroh::Endpoint {
        &self.endpoint
    }

    /// Closes the endpoint and every connection of it.
    pub async fn close(&self) {
        if let Some(present) = &self.hooks.0.present {
            lock(&present.endpoint).take();
        }
        self.endpoint.close().await;
    }
}

/// The builder of an [`Endpoint`].
#[must_use]
pub struct Builder {
    key: SecretKey,
    relay: Option<RelayUrl>,
    admit: Option<Arc<dyn Admit>>,
    present: Option<(Signature, Alpn)>,
    relay_token: Option<String>,
    port: Option<u16>,
    #[cfg(feature = "test-utils")]
    loopback: Option<Loopback>,
}

impl fmt::Debug for Builder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Builder")
            .field("id", &self.key.public())
            .field("relay", &self.relay)
            .finish_non_exhaustive()
    }
}

impl Builder {
    /// Returns the builder of an endpoint under `key`, on n0's relays and `relay`, if any: an
    /// operator's endpoint, whose key is no seed's.
    pub fn new(key: SecretKey, relay: Option<RelayUrl>) -> Builder {
        Builder {
            key,
            relay,
            admit: None,
            present: None,
            relay_token: None,
            port: None,
            #[cfg(feature = "test-utils")]
            loopback: None,
        }
    }

    /// Admits each peer `admit` admits, on the protocol it connects on, and refuses every other;
    /// without one, no peer is admitted.
    pub fn admit(self, admit: impl Admit) -> Builder {
        Builder {
            admit: Some(Arc::new(admit)),
            ..self
        }
    }

    /// Presents `signature` to each peer before the first connection to it on another protocol:
    /// a connection on `alpn` that sends the signature's 64 bytes and reads [`PRESENTED`], held
    /// open while the endpoint connects to the peer. A peer that does not answer so is not
    /// connected to.
    pub fn present(self, signature: Signature, alpn: Alpn) -> Builder {
        Builder {
            present: Some((signature, alpn)),
            ..self
        }
    }

    /// Connects to the locket's relay carrying `token` as iroh's relay auth token, which the
    /// relay's access control reads: an operator's endpoint carries the locket key's signature
    /// over its id. n0's relays are sent no token.
    pub fn relay_token(self, token: impl Into<String>) -> Builder {
        Builder {
            relay_token: Some(token.into()),
            ..self
        }
    }

    /// Binds UDP port `port` on IPv4, as a host's endpoint binds [`PORT`](crate::PORT).
    pub fn port(self, port: u16) -> Builder {
        Builder {
            port: Some(port),
            ..self
        }
    }

    /// Binds on `network`: on loopback alone, finding and found by its other endpoints, or on a
    /// [`Loopback::relayed`] network through its relays alone.
    #[cfg(feature = "test-utils")]
    pub fn loopback(self, network: &Loopback) -> Builder {
        Builder {
            loopback: Some(network.clone()),
            ..self
        }
    }

    /// Binds the endpoint.
    ///
    /// # Errors
    ///
    /// [`Error::Bind`] if it cannot bind, as while another socket holds its port.
    pub async fn bind(self) -> Result<Endpoint> {
        let hooks = Hooks(Arc::new(Shared {
            admit: self.admit,
            present: self.present.map(|(signature, alpn)| Present {
                signature,
                alpn,
                endpoint: Mutex::default(),
                held: Mutex::default(),
            }),
        }));
        #[cfg(feature = "test-utils")]
        let id = self.key.public();
        let builder = iroh::Endpoint::builder(presets::Minimal)
            .secret_key(self.key)
            .hooks(hooks.clone());
        #[cfg(feature = "test-utils")]
        let (builder, relays) = match &self.loopback {
            Some(network) => match &network.relays {
                None => (
                    builder
                        .relay_mode(RelayMode::Disabled)
                        .clear_ip_transports()
                        .bind_addr(network.address(id).await)
                        .expect("loopback is a bind address")
                        .address_lookup(network.lookup.clone()),
                    None,
                ),
                Some(relays) => (
                    builder
                        .clear_ip_transports()
                        .ca_tls_config(iroh::tls::CaTlsConfig::insecure_skip_verify())
                        .dns_resolver(iroh::dns::DnsResolver::custom(Localhost)),
                    Some(RelayMap::from_iter(relays.iter().cloned())),
                ),
            },
            None => (builder, Some(n0())),
        };
        #[cfg(not(feature = "test-utils"))]
        let relays = Some(n0());
        let builder = match relays {
            None => builder,
            Some(relays) => {
                if let Some(relay) = self.relay {
                    let config = RelayConfig::from(relay.clone());
                    let config = match self.relay_token {
                        Some(token) => config.with_auth_token(token),
                        None => config,
                    };
                    relays.insert(relay, Arc::new(config));
                }
                builder
                    .address_lookup(RelayLookup(relays.urls()))
                    .relay_mode(RelayMode::Custom(relays))
            }
        };
        let builder = match self.port {
            Some(port) => builder
                .bind_addr(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)))
                .expect("the unspecified address is a bind address"),
            None => builder,
        };
        let endpoint = builder.bind().await.map_err(|source| Error::Bind {
            port: self.port.unwrap_or(0),
            source: Box::new(source),
        })?;
        #[cfg(feature = "test-utils")]
        if let Some(network) = self.loopback.filter(|network| network.relays.is_none()) {
            network.lookup.add_endpoint_info(endpoint.addr());
        }
        if let Some(present) = &hooks.0.present {
            *lock(&present.endpoint) = Some(endpoint.clone());
        }
        Ok(Endpoint { endpoint, hooks })
    }
}

/// Admits every peer on every protocol: an open endpoint, for tests.
#[cfg(feature = "test-utils")]
#[derive(Debug, Clone, Copy, Default)]
pub struct Open;

#[cfg(feature = "test-utils")]
impl Admit for Open {
    fn admits(&self, _: &EndpointId, _: &Alpn) -> bool {
        true
    }
}

/// A network on loopback for tests: the endpoints bound on it ([`Builder::loopback`]) find each
/// other and no endpoint off it. Clones are the same network.
///
/// On a network made [`Loopback::stable`], an endpoint bound again under a key the network has
/// seen binds the address it had once the endpoint before released it, within a second, as a
/// host's endpoint keeps its address, its relay's URL, across a restart; on any other, it binds
/// any port and is found there. On a network made [`Loopback::relayed`], endpoints reach each
/// other through relays alone.
#[cfg(feature = "test-utils")]
#[derive(Debug, Clone, Default)]
pub struct Loopback {
    lookup: address_lookup::memory::MemoryLookup,
    stable: bool,
    relays: Option<Vec<RelayUrl>>,
}

#[cfg(feature = "test-utils")]
impl Loopback {
    /// Returns a network on which an endpoint bound again keeps its address.
    #[must_use]
    pub fn stable() -> Loopback {
        Loopback {
            stable: true,
            ..Loopback::default()
        }
    }

    /// Returns a network whose endpoints reach each other through relays a test runs on loopback
    /// alone, as iroh's `test_utils::run_relay_server`: the locket's relay an endpoint states, and
    /// `fallback` in place of n0's. An endpoint trusts any certificate a relay presents and
    /// resolves every name to 127.0.0.1.
    #[must_use]
    pub fn relayed(fallback: impl IntoIterator<Item = RelayUrl>) -> Loopback {
        Loopback {
            relays: Some(fallback.into_iter().collect()),
            ..Loopback::default()
        }
    }

    /// Makes `endpoint`, bound on another network, found on this one.
    pub fn join(&self, endpoint: &Endpoint) {
        self.lookup.add_endpoint_info(endpoint.endpoint.addr());
    }

    /// Returns the address `id` binds: on a stable network the one it had once free, and else
    /// any port of loopback.
    async fn address(&self, id: EndpointId) -> SocketAddr {
        let any = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
        let held = self.lookup.get_endpoint_info(id).filter(|_| self.stable);
        let Some(held) = held.and_then(|info| info.into_endpoint_addr().ip_addrs().next().copied())
        else {
            return any;
        };
        for _ in 0..100 {
            if std::net::UdpSocket::bind(held).is_ok() {
                return held;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        any
    }
}

/// A resolver of every name to 127.0.0.1, where a test's relay listens
/// (`iroh::dns::DnsResolver::custom(Localhost)`).
#[cfg(feature = "test-utils")]
#[derive(Debug, Clone, Copy)]
pub struct Localhost;

#[cfg(feature = "test-utils")]
impl iroh::dns::Resolver for Localhost {
    fn lookup_ipv4(
        &self,
        _: String,
    ) -> futures_util::future::BoxFuture<
        'static,
        Result<iroh::dns::BoxIter<Ipv4Addr>, iroh::dns::DnsError>,
    > {
        Box::pin(async { Ok(Box::new([Ipv4Addr::LOCALHOST].into_iter()) as iroh::dns::BoxIter<_>) })
    }

    fn lookup_ipv6(
        &self,
        _: String,
    ) -> futures_util::future::BoxFuture<
        'static,
        Result<iroh::dns::BoxIter<std::net::Ipv6Addr>, iroh::dns::DnsError>,
    > {
        Box::pin(async { Ok(Box::new(std::iter::empty()) as iroh::dns::BoxIter<_>) })
    }

    fn lookup_txt(
        &self,
        _: String,
    ) -> futures_util::future::BoxFuture<
        'static,
        Result<iroh::dns::BoxIter<iroh::dns::TxtRecordData>, iroh::dns::DnsError>,
    > {
        Box::pin(async { Ok(Box::new(std::iter::empty()) as iroh::dns::BoxIter<_>) })
    }

    fn clear_cache(&self) {}

    fn reset(&self) -> Box<dyn iroh::dns::Resolver> {
        Box::new(Localhost)
    }
}

/// Returns iroh's n0 relays, as its preset `N0` sets them.
fn n0() -> RelayMap {
    iroh::endpoint::default_relay_mode().relay_map()
}

/// The address lookup of an endpoint's relays: a peer homes on one of them, and iroh sends a
/// connection's first packets through each of a peer's relays until one answers.
#[derive(Debug)]
struct RelayLookup(Vec<RelayUrl>);

impl AddressLookup for RelayLookup {
    /// Resolves `endpoint` to its id at each of the relays.
    fn resolve(
        &self,
        endpoint: EndpointId,
    ) -> Option<BoxStream<'static, Result<Item, address_lookup::Error>>> {
        let relays = self.0.iter().cloned().map(TransportAddr::Relay);
        let address = EndpointAddr::from_parts(endpoint, relays);
        let item = Item::new(EndpointInfo::from(address), "relay_lookup", None);
        Some(stream::iter([Ok(item)]).boxed())
    }
}

/// An endpoint's hooks: its admission of each connection it accepts, and its presentation before
/// each it makes. Clones share one state.
#[derive(Clone)]
struct Hooks(Arc<Shared>);

impl fmt::Debug for Hooks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Hooks").finish_non_exhaustive()
    }
}

/// What the clones of an endpoint's hooks share.
struct Shared {
    admit: Option<Arc<dyn Admit>>,
    present: Option<Present>,
}

/// The connection held open to a peer presented to, with whether a connection after the one it
/// was made for has used it.
type Held = Arc<tokio::sync::Mutex<Option<(Connection, bool)>>>;

/// An endpoint's presentation: its signature, the protocol it is presented on, the endpoint once
/// bound, and the connection held open to each peer presented to, with whether a connection
/// after the one it was made for has used it.
struct Present {
    signature: Signature,
    alpn: Alpn,
    endpoint: Mutex<Option<iroh::Endpoint>>,
    held: Mutex<BTreeMap<EndpointId, Held>>,
}

impl Present {
    /// Returns whether this endpoint holds an open presentation to `peer`, presenting if it
    /// holds none.
    async fn presented(&self, peer: EndpointId) -> bool {
        let slot = Arc::clone(lock(&self.held).entry(peer).or_default());
        let mut held = slot.lock().await;
        if let Some((connection, reused)) = held.as_mut()
            && connection.close_reason().is_none()
        {
            *reused = true;
            return true;
        }
        let Some(endpoint) = lock(&self.endpoint).clone() else {
            return false;
        };
        *held = (self.present(&endpoint, peer).await).map(|connection| (connection, false));
        held.is_some()
    }

    /// Drops the presentation to `peer` that a connection after the one it was made for used,
    /// and returns whether it held one; one made for the last connection is kept.
    async fn stale(&self, peer: EndpointId) -> bool {
        let Some(slot) = lock(&self.held).get(&peer).cloned() else {
            return true;
        };
        let mut held = slot.lock().await;
        match held.take() {
            Some((connection, true)) => {
                connection.close(0u32.into(), b"presenting again");
                true
            }
            Some(fresh) => {
                *held = Some(fresh);
                false
            }
            None => true,
        }
    }

    /// Opens a connection to `peer` on the presentation's protocol, sends the signature, and
    /// returns the connection once the peer answers [`PRESENTED`].
    async fn present(&self, endpoint: &iroh::Endpoint, peer: EndpointId) -> Option<Connection> {
        let presented = async {
            let connection = endpoint.connect(peer, self.alpn.as_bytes()).await?;
            let (mut send, mut recv) = connection.open_bi().await?;
            send.write_all(&self.signature.to_bytes()).await?;
            send.finish()?;
            let answer = recv.read_to_end(1).await?;
            if answer == [PRESENTED] {
                Ok::<_, Box<dyn std::error::Error + Send + Sync>>(connection)
            } else {
                Err(format!("peer refused presentation: answered {answer:?}").into())
            }
        };
        let presented = tokio::time::timeout(ANSWER, presented).await;
        let presented = presented.unwrap_or_else(|_| Err("no answer to presentation".into()));
        presented
            .inspect_err(|error| debug!(%peer, error = %Report::new(&**error), "failed to present"))
            .ok()
    }
}

impl EndpointHooks for Hooks {
    /// Connects on the presentation's protocol at once, and on any other once presented.
    async fn before_connect<'a>(
        &'a self,
        remote: &'a EndpointAddr,
        alpn: &'a [u8],
    ) -> BeforeConnectOutcome {
        match &self.0.present {
            Some(present) if alpn != present.alpn.as_bytes() => {
                if present.presented(remote.id).await {
                    BeforeConnectOutcome::Accept
                } else {
                    BeforeConnectOutcome::Reject
                }
            }
            _ => BeforeConnectOutcome::Accept,
        }
    }

    /// Accepts a connection this endpoint made, and one it accepted if its [`Admit`] admits the
    /// peer on the connection's protocol.
    async fn after_handshake(&self, connection: &Connection) -> AfterHandshakeOutcome {
        let peer = connection.remote_id();
        let admitted = connection.side() == Side::Client
            || self.0.admit.as_ref().is_some_and(|admit| {
                Alpn::try_from(connection.alpn()).is_ok_and(|alpn| admit.admits(&peer, &alpn))
            });
        if admitted {
            return AfterHandshakeOutcome::Accept;
        }
        debug!(%peer, "closed connection from peer not admitted");
        AfterHandshakeOutcome::Reject {
            error_code: NOT_ADMITTED,
            reason: b"not admitted".to_vec(),
        }
    }
}

/// Returns whether `error` fails a request of an [`Endpoint::client`] because its peer does not
/// admit this endpoint: the peer closed the connection with [`NOT_ADMITTED`].
#[must_use]
pub fn is_refused(error: &irpc::Error) -> bool {
    error.remote_code() == irpc::rpc::ErrorCode::from_code(NOT_ADMITTED)
}

/// Returns whether the peer closed the connection `error` ends with [`NOT_ADMITTED`].
pub(crate) fn closed_so(error: &ConnectionError) -> bool {
    matches!(error, ConnectionError::ApplicationClosed(close) if close.error_code == NOT_ADMITTED)
}

/// Returns whether `error` or an error of its chain is a close with [`NOT_ADMITTED`].
fn refused_in(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut chain = std::iter::successors(Some(error), |error| error.source());
    chain.any(|error| error.downcast_ref().is_some_and(closed_so))
}

/// Locks `mutex`, recovering its value from a poisoned lock: each value here is replaced whole.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
