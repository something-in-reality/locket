//! The network of a locket: the log between hosts, and logins.
//!
//! [`Net`] is the connection of a machine to the others. Its [`log`](Net::log) is that of another
//! host, and [`serve`](Net::serve) serves the log of this one. A [`login`](Net::login) is a stream
//! to a host that does not depend on the log.
//!
//! # Examples
//!
//! The log host serves its log and accepts logins:
//!
//! ```no_run
//! use locket_core::{Author, DurableLog, PublicKey, SecretKey};
//! use locket_net::{Net, Public, Stream};
//!
//! # async fn start_session(stream: Stream) {}
//! async fn run<L: DurableLog + 'static, F: Future<Output = L> + Send + 'static>(
//!     key: SecretKey,
//!     locket: PublicKey,
//!     log: impl Fn(Author) -> F + Send + Sync + 'static,
//! ) -> Result<(), Box<dyn std::error::Error>> {
//!     let net = Net::host(key, locket, Public).await?;
//!     let router = net.serve(Some(log), start_session).spawn();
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
mod server;
mod wire;

use std::{collections::BTreeMap, io, pin::pin, sync::Arc};

use futures::{FutureExt, StreamExt};
use iroh::{
    Endpoint, RelayConfig, RelayUrl,
    endpoint::{
        Builder, Connection, RecvStream, SendStream,
        presets::{self, Preset},
    },
    protocol::{Router, RouterBuilder},
};
use iroh_mdns_address_lookup::MdnsAddressLookup;
use locket_core::{Author, DurableLog, HostName, PublicKey, SecretKey, relay_token};
use tokio::{io::Join, sync::watch};

use crate::{client::Client, server::Handler, wire::Call};

pub use iroh::endpoint::BindError;

/// The relays and the address lookup that iroh's maintainers run, and mDNS in the local network.
#[derive(Clone, Copy, Debug)]
pub struct Public;

impl Preset for Public {
    fn apply(self, builder: Builder) -> Builder {
        presets::N0.apply(builder).address_lookup(MdnsAddressLookup::builder())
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
    hosts: watch::Sender<BTreeMap<HostName, usize>>,
}

/// The bytes of a login, in both directions.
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
    /// transferred through a temporary file, and [`load`](locket_core::Log::load) returns it after
    /// it has verified the digest.
    #[must_use]
    pub fn log(&self, host: PublicKey) -> impl DurableLog + Clone + use<> {
        Client::new(self.clone(), host)
    }

    /// Opens a login at `host`.
    ///
    /// # Errors
    ///
    /// Returns an error if the host can't be reached. If the host rejects the login, reading from
    /// the stream returns an error or nothing.
    pub async fn login(&self, host: PublicKey) -> io::Result<Stream> {
        let (to, from) = wire::call(&self.connect(host).await?, &Call::Login).await?;
        Ok(tokio::io::join(from, to))
    }

    /// Returns a router that accepts connections once it is spawned, until it is shut down or
    /// dropped. Other protocols of iroh can be added to it.
    ///
    /// The host accepts a login only from a holder of the locket's key, and passes its stream to
    /// `login`.
    ///
    /// The log host has a `log`. It returns the log for a peer, given the author of the peer's
    /// batches: [`Author::Locket`] or [`Author::Host`]. The calls of the peers wait for it, and
    /// logins do not. Its futures are ready when what they return is durable. The log is served to the holders of the locket's key and to the hosts of the
    /// current configuration, and a host that is removed loses its connection. Only a holder of the
    /// key can append a configuration.
    pub fn serve<L, G, F>(
        &self,
        log: Option<impl Fn(Author) -> G + Send + Sync + 'static>,
        login: impl Fn(Stream) -> F + Send + Sync + 'static,
    ) -> RouterBuilder
    where
        L: DurableLog + 'static,
        G: Future<Output = L> + Send + 'static,
        F: Future<Output = ()> + Send + 'static,
    {
        let handler = Handler {
            net: self.clone(),
            log: log.map(|log| Box::new(move |peer| log(peer).boxed()) as _),
            login: Box::new(move |stream| login(stream).boxed()),
        };
        Router::builder(self.endpoint.clone()).accept(wire::ALPN, handler)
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
        let endpoint = Endpoint::builder(preset).secret_key(id).bind().await?;
        let (connections, hosts) = (watch::Sender::default(), watch::Sender::default());
        Ok(Self { endpoint, key, locket, connections, hosts })
    }

    /// Returns the iroh endpoint, on which other protocols can run.
    #[must_use]
    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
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
    pub async fn use_relay(&self, url: RelayUrl) {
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
