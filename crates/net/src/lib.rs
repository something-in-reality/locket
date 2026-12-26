//! The network of a locket: the state of its hosts, the log between them, and streams of other
//! protocols.
//!
//! [`Net`] is the connection of a machine to the others. Its [`log`](Net::log) is that of another
//! host, and [`serve`](Net::serve) serves the log of this one. A [`stream`](Net::stream) carries
//! another [`Protocol`]. On a host, [`follow`](Net::follow) keeps the [`State`] of the hosts, which
//! determines whose connections the host accepts.
//!
//! # Examples
//!
//! The log host serves its log and accepts logins:
//!
//! ```no_run
//! use locket_core::{Author, Log, PublicKey, SecretKey};
//! use locket_net::{Net, Protocol, Public, Stream};
//!
//! # async fn start_session(peer: Author, protocol: Protocol, stream: Stream) {}
//! async fn run<L: Log + 'static, F: Future<Output = L> + Send + 'static>(
//!     key: SecretKey,
//!     locket: PublicKey,
//!     log: impl Fn(Author) -> F + Send + Sync + 'static,
//! ) -> Result<(), Box<dyn std::error::Error>> {
//!     let net = Net::host(key, locket, Public).await?;
//!     let router = net.serve(Some(log), start_session);
//!     net.online().await;
//!     # std::future::pending::<()>().await;
//!     router.shutdown().await?;
//!     Ok(())
//! }
//! ```
//!
//! The user's machine reads the log:
//!
//! ```no_run
//! use locket_core::{Key, Log, PublicKey, SecretKey};
//! use locket_net::{Net, Public};
//!
//! async fn print(locket: SecretKey, log_host: PublicKey) -> Result<(), Box<dyn std::error::Error>> {
//!     let log = Net::locket(locket, Public).await?.log(log_host);
//!     for event in log.read(&[Key::ALL], None).await.events {
//!         println!("{} {}", event.position, event.key);
//!     }
//!     Ok(())
//! }
//! ```

mod client;
mod mdns;
mod server;
mod state;
mod wire;

use std::{
    collections::{BTreeMap, HashMap},
    io,
    pin::pin,
    sync::Arc,
};

use futures::{FutureExt, StreamExt, future::join_all};
use iroh::{
    Endpoint, RelayConfig, RelayUrl,
    endpoint::{
        Builder, Connection, QuicTransportConfig, RecvStream, SendStream,
        presets::{self, Preset},
    },
    protocol::Router,
};
use locket_core::{Author, HostName, Log, PublicKey, SecretKey, relay_token};
use tokio::{
    io::Join,
    sync::{Mutex, SetOnce, watch},
};

use crate::{client::Client, server::Handler, wire::Call};

pub use iroh::endpoint::BindError;
pub use state::{RELAY, State};
pub use wire::Protocol;

/// The streams that a peer can have open on a connection. The default of iroh, 100, is less than
/// the visitors whose requests a host can pass on, and the log would wait for them.
const STREAMS: u32 = 1024;

/// The relays and the address lookup that iroh's maintainers run, and mDNS in the local network.
#[derive(Clone, Copy, Debug)]
pub struct Public;

impl Preset for Public {
    fn apply(self, builder: Builder) -> Builder {
        presets::N0.apply(builder).address_lookup(mdns::Builder)
    }
}

/// The connection of a machine to the hosts of its locket.
///
/// It is an iroh endpoint. Clones share it.
#[derive(Clone, Debug)]
pub struct Net {
    endpoint: Endpoint,
    /// The key that signs the proof of each connection.
    key: SecretKey,
    /// The public key of the locket.
    locket: PublicKey,
    /// The number of connections to other machines of the locket.
    connections: watch::Sender<usize>,
    /// The connections that this machine has opened, by their hosts.
    opened: Arc<Mutex<Opened>>,
    state: Arc<SetOnce<watch::Sender<State>>>,
    hosts: watch::Sender<BTreeMap<HostName, usize>>,
}

type Opened = HashMap<PublicKey, Arc<Mutex<Option<Connection>>>>;

/// The bytes of another protocol, in both directions.
pub type Stream = Join<RecvStream, SendStream>;

impl Net {
    /// Connects a host of the locket `locket`. Its endpoint ID is the public half of `key`.
    ///
    /// `preset` configures the relays, and how the addresses of other hosts are found, such as [`Public`].
    ///
    /// # Errors
    ///
    /// Returns an error if the endpoint can't be bound.
    pub async fn host(
        key: SecretKey,
        locket: PublicKey,
        preset: impl Preset,
    ) -> Result<Self, BindError> {
        Self::bind(key.clone(), key, locket, preset).await
    }

    /// Connects a machine that holds the key of the locket.
    ///
    /// Several machines can hold the key: the endpoint ID is a new one, and each connection begins
    /// with a proof that the machine holds `key`.
    ///
    /// # Errors
    ///
    /// Returns an error if the endpoint can't be bound.
    pub async fn locket(key: SecretKey, preset: impl Preset) -> Result<Self, BindError> {
        let locket = key.public();
        Self::bind(SecretKey::generate(), key, locket, preset).await
    }

    /// Returns the log that `host` serves.
    ///
    /// It connects when it is used, and again after 1 s when the connection is lost. A blob is
    /// transferred through a temporary file, and [`load`](Log::load) returns it after
    /// it has verified the digest.
    #[must_use]
    pub fn log(&self, host: PublicKey) -> impl Log + Clone + use<> {
        Client::new(self.clone(), host)
    }

    /// Opens a stream to `host`.
    ///
    /// # Errors
    ///
    /// Returns an error if the host can't be reached. If the host rejects the stream, reading from
    /// it returns an error or nothing.
    pub async fn stream(&self, host: PublicKey, protocol: Protocol) -> io::Result<Stream> {
        let (to, from) = self.call(host, &Call::Stream(protocol)).await?;
        Ok(tokio::io::join(from, to))
    }

    /// Accepts the connections of other machines until the router is shut down or dropped.
    ///
    /// A machine is accepted if it holds the key of the locket, or if it is a host of the
    /// [`State`]. A host that is removed loses its connection. The hosts wait until
    /// [`follow`](Self::follow) has read the log, and the holders of the key do not.
    ///
    /// Each stream is passed to `stream` with its peer. A [`Protocol::Login`] is one of
    /// [`Author::Locket`], and every other stream is one of an [`Author::Host`].
    ///
    /// The log host has a `log`. It returns the log for a peer, given the author of the peer's
    /// batches. Only a holder of the key can append a configuration.
    pub fn serve<L, G, F>(
        &self,
        log: Option<impl Fn(Author) -> G + Send + Sync + 'static>,
        stream: impl Fn(Author, Protocol, Stream) -> F + Send + Sync + 'static,
    ) -> Router
    where
        L: Log + 'static,
        G: Future<Output = L> + Send + 'static,
        F: Future<Output = ()> + Send + 'static,
    {
        let handler = Handler {
            net: self.clone(),
            log: log.map(|log| Box::new(move |peer| log(peer).boxed()) as _),
            stream: Box::new(move |peer, protocol, bytes| stream(peer, protocol, bytes).boxed()),
        };
        Router::builder(self.endpoint.clone()).accept(wire::ALPN, handler).spawn()
    }

    /// Keeps the state of the hosts equal to `log`, and uses the relays of the public hosts. Does
    /// not return.
    pub async fn follow(&self, log: &impl Log) {
        let page = log.read(&State::keys(), None).await;
        let (mut state, mut after) = (State::default(), page.position);
        state.apply(page, &self.locket);
        let _ = self.state.set(watch::Sender::new(state));
        let state = self.state.wait().await;
        loop {
            let relays = state.borrow().relays();
            join_all(relays.into_iter().map(|url| self.use_relay(url))).await;
            let page = log.read(&State::keys(), Some(after)).await;
            after = page.position;
            state.send_modify(|state| state.apply(page, &self.locket));
        }
    }

    /// Returns the state of the hosts, once [`follow`](Self::follow) has read the log.
    pub async fn state(&self) -> watch::Receiver<State> {
        self.state.wait().await.subscribe()
    }

    /// Returns the hosts that are connected to the log of this host, or were in the last 60 s, and
    /// the number of their connections.
    #[must_use]
    pub fn hosts(&self) -> watch::Receiver<BTreeMap<HostName, usize>> {
        self.hosts.subscribe()
    }

    /// Waits until this machine is connected to a relay or to another machine of the locket.
    ///
    /// A connection that is broken counts for up to 20 s.
    pub async fn online(&self) {
        let mut connections = self.connections.subscribe();
        tokio::select! {
            () = self.endpoint.online() => {}
            _ = connections.wait_for(|connections| *connections > 0) => {}
        }
    }

    async fn bind(
        id: SecretKey,
        key: SecretKey,
        locket: PublicKey,
        preset: impl Preset,
    ) -> Result<Self, BindError> {
        let streams = QuicTransportConfig::builder().max_concurrent_bidi_streams(STREAMS.into());
        let endpoint = Endpoint::builder(preset).secret_key(id).transport_config(streams.build());
        Ok(Self {
            endpoint: endpoint.bind().await?,
            key,
            locket,
            connections: watch::Sender::default(),
            opened: Arc::default(),
            state: Arc::default(),
            hosts: watch::Sender::default(),
        })
    }

    /// Returns the iroh endpoint.
    #[must_use]
    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Opens a stream with a call, on a new connection if there is none.
    async fn call(&self, host: PublicKey, call: &Call) -> io::Result<(SendStream, RecvStream)> {
        let opened = Arc::clone(self.opened.lock().await.entry(host).or_default());
        let mut opened = opened.lock().await;
        let connection = match opened.take().filter(|it| it.close_reason().is_none()) {
            Some(connection) => connection,
            None => self.connect(host).await?,
        };
        let connection = opened.insert(connection).clone();
        drop(opened);
        let (mut to, from) = connection.open_bi().await?;
        wire::send(&mut to, call).await?;
        Ok((to, from))
    }

    async fn connect(&self, host: PublicKey) -> io::Result<Connection> {
        self.use_relay_of(host).await;
        let connection = self.endpoint.connect(host, wire::ALPN).await.map_err(io::Error::other)?;
        let proof = self.key.sign(&wire::proof(&connection)?);
        connection.open_uni().await?.write_all(&proof.to_bytes()).await?;
        self.count(&connection);
        Ok(connection)
    }

    /// Uses a relay of the locket, beside those with which this machine was connected.
    async fn use_relay(&self, url: RelayUrl) {
        let relay = RelayConfig::new(url.clone(), None).with_auth_token(relay_token(&self.locket));
        self.endpoint.insert_relay(url, Arc::new(relay)).await;
    }

    /// Uses the relay that `host` prefers, if it is one of the locket: only those have no TLS.
    async fn use_relay_of(&self, host: PublicKey) {
        let Ok(lookup) = self.endpoint.address_lookup() else { return };
        let mut found = pin!(lookup.resolve(host).filter_map(async |item| item.ok()?.ok()));
        let found = found.next().await;
        let urls = found.iter().flat_map(|item| item.endpoint_info().relay_urls());
        for url in urls.filter(|url| url.scheme() == "http") {
            self.use_relay(url.clone()).await;
        }
    }

    /// Counts `connection` until it is closed.
    fn count(&self, connection: &Connection) {
        let (connections, closed) = (self.connections.clone(), connection.weak_handle().closed());
        connections.send_modify(|connections| *connections += 1);
        tokio::spawn(async move {
            closed.await;
            connections.send_modify(|connections| *connections -= 1);
        });
    }
}
