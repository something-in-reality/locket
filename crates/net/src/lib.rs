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
//! use locket_core::{Author, Log, PublicKey, SecretKey};
//! use locket_net::{Net, Stream, presets};
//!
//! # async fn start_session(stream: Stream) {}
//! async fn run<L: Log + 'static>(
//!     key: SecretKey,
//!     locket: PublicKey,
//!     log: impl Fn(Author) -> L + Send + Sync + 'static,
//! ) -> Result<(), Box<dyn std::error::Error>> {
//!     let net = Net::host(key, presets::N0).await?;
//!     let router = net.serve(locket, Some(log), start_session);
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
//! use locket_net::{Net, presets};
//!
//! async fn print(locket: SecretKey, log_host: PublicKey) -> Result<(), Box<dyn std::error::Error>> {
//!     let log = Net::locket(locket, presets::N0).await?.log(log_host);
//!     for event in log.read(&[Key::ALL], None).await.events {
//!         println!("{} {}", event.position, event.key);
//!     }
//!     Ok(())
//! }
//! ```

mod client;
mod server;
mod wire;

use std::{collections::BTreeMap, io};

use iroh::{
    Endpoint,
    endpoint::{Connection, RecvStream, SendStream, presets::Preset},
    protocol::Router,
};
use locket_core::{Author, HostName, Log, PublicKey, SecretKey};
use tokio::{io::Join, sync::watch};

use crate::{
    client::Client,
    server::{LogHandler, LoginHandler},
};

pub use iroh::endpoint::{BindError, presets};

/// The connection of a machine to the hosts of its locket.
///
/// It is an iroh endpoint. Clones share it.
#[derive(Clone, Debug)]
pub struct Net {
    endpoint: Endpoint,
    /// The key that signs the proof of each connection.
    key: SecretKey,
    /// Whether another machine of the locket has been connected.
    connected: watch::Sender<bool>,
    hosts: watch::Sender<BTreeMap<HostName, usize>>,
}

/// The bytes of a login, in both directions.
pub type Stream = Join<RecvStream, SendStream>;

impl Net {
    /// Connects a host, whose endpoint ID is the public half of `key`.
    ///
    /// `preset` configures the relays, and how the addresses of other hosts are found.
    ///
    /// # Errors
    ///
    /// Returns an error if the endpoint can't be bound.
    pub async fn host(key: SecretKey, preset: impl Preset) -> Result<Self, BindError> {
        Self::bind(key.clone(), key, preset).await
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
        Self::bind(SecretKey::generate(), key, preset).await
    }

    /// Returns the log that `host` serves.
    ///
    /// It connects when it is used, and again after 1 s when the connection is lost. A blob is
    /// transferred through a temporary file, and [`load`](Log::load) returns it after it has
    /// verified the digest.
    ///
    /// # Panics
    ///
    /// Panics if it is called outside of a Tokio runtime.
    #[must_use]
    pub fn log(&self, host: PublicKey) -> impl Log + use<> {
        Client::new(self.clone(), host)
    }

    /// Opens a login at `host`.
    ///
    /// # Errors
    ///
    /// Returns an error if the host can't be reached. If the host rejects the login, reading from
    /// the stream returns an error.
    pub async fn login(&self, host: PublicKey) -> io::Result<Stream> {
        let (_, to, from) = self.connect(host, wire::LOGIN).await?;
        Ok(tokio::io::join(from, to))
    }

    /// Accepts connections until the router is shut down or dropped.
    ///
    /// The host accepts a login only from a holder of the key whose public half is `locket`, and
    /// passes its stream to `login`.
    ///
    /// The log host has a `log`. It returns the log for a peer, given the author of the peer's
    /// batches: [`Author::Locket`] or [`Author::Host`]. Its futures are ready when what they return
    /// is durable. The log is served to the holders of the locket's key and to the hosts of the
    /// current configuration, and a host that is removed loses its connection. Only a holder of the
    /// key can append a configuration.
    pub fn serve<L, F>(
        &self,
        locket: PublicKey,
        log: Option<impl Fn(Author) -> L + Send + Sync + 'static>,
        login: impl Fn(Stream) -> F + Send + Sync + 'static,
    ) -> Router
    where
        L: Log + 'static,
        F: Future<Output = ()> + Send + 'static,
    {
        let net = self.clone();
        let mut router = Router::builder(self.endpoint.clone())
            .accept(wire::LOGIN, LoginHandler { net: net.clone(), locket, login });
        if let Some(log) = log {
            router = router.accept(wire::LOG, LogHandler { net, locket, log });
        }
        router.spawn()
    }

    /// Returns the hosts that are connected to the log of this host, or were in the last 60 s, and
    /// the number of their connections.
    #[must_use]
    pub fn hosts(&self) -> watch::Receiver<BTreeMap<HostName, usize>> {
        self.hosts.subscribe()
    }

    /// Waits until this machine has connected to a relay or to another machine of the locket.
    pub async fn online(&self) {
        let mut connected = self.connected.subscribe();
        tokio::select! {
            () = self.endpoint.online() => {}
            _ = connected.wait_for(|connected| *connected) => {}
        }
    }

    async fn bind(id: SecretKey, key: SecretKey, preset: impl Preset) -> Result<Self, BindError> {
        let endpoint = Endpoint::builder(preset).secret_key(id).bind().await?;
        Ok(Self {
            endpoint,
            key,
            connected: watch::Sender::default(),
            hosts: watch::Sender::default(),
        })
    }

    /// Opens a connection and its first stream, which begins with the proof.
    async fn connect(
        &self,
        host: PublicKey,
        protocol: &[u8],
    ) -> io::Result<(Connection, SendStream, RecvStream)> {
        let connection = self.endpoint.connect(host, protocol).await.map_err(io::Error::other)?;
        let (mut to, from) = connection.open_bi().await?;
        to.write_all(&self.key.sign(&wire::proof(&connection)?).to_bytes()).await?;
        self.connected.send_replace(true);
        Ok((connection, to, from))
    }
}
