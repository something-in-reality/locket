use std::io;
use std::sync::Arc;

use iroh::endpoint::{BindError, Connection, default_relay_mode, presets};
use iroh::protocol::Router;
use iroh::{Endpoint, EndpointAddr, RelayMap, TransportAddr};
use locket_core::{Accepted, HostKey, PublicKey};
use tokio::sync::watch;

use crate::server::Handler;
use crate::{Client, Log};

/// The protocol of the streams between hosts.
const ALPN: &[u8] = b"locket/0.6";

/// The iroh endpoint of a host. Clones share it.
#[derive(Debug, Clone)]
pub struct Net {
    endpoint: Endpoint,
    relays: RelayMap,
    /// Whether the endpoint has connected to another host.
    connected: Arc<watch::Sender<bool>>,
}

impl Net {
    /// Binds the endpoint of the host with the key `key`.
    ///
    /// The endpoint uses iroh's public relays, and addresses every other host by them.
    ///
    /// # Errors
    ///
    /// Returns an error if no UDP socket can be bound.
    pub async fn bind(key: &HostKey) -> Result<Net, BindError> {
        let relays = default_relay_mode();
        let builder = Endpoint::builder(presets::Minimal).secret_key(key.secret_key());
        let endpoint = builder.relay_mode(relays.clone()).bind().await?;
        Ok(Net::new(endpoint, relays.relay_map()))
    }

    /// Uses `endpoint`, which finds other hosts by `relays` or by its own address lookup.
    #[must_use]
    pub fn new(endpoint: Endpoint, relays: RelayMap) -> Net {
        Net {
            endpoint,
            relays,
            connected: Arc::default(),
        }
    }

    /// Returns a client of the log that the host `id` serves.
    #[must_use]
    pub fn host(&self, id: PublicKey) -> Client {
        Client::host(self.clone(), id)
    }

    /// Serves `log` to other hosts until the returned router shuts down.
    ///
    /// The newest deployment in `newest` decides which peers the host accepts.
    #[must_use]
    pub fn serve(&self, newest: watch::Receiver<Option<Arc<Accepted>>>, log: impl Log) -> Router {
        let log = Arc::new(log);
        let router = Router::builder(self.endpoint.clone());
        router.accept(ALPN, Handler { log, newest }).spawn()
    }

    // r[system.confirm]
    /// Waits until the endpoint has connected to a relay or to another host.
    pub async fn connected(&self) {
        let mut connected = self.connected.subscribe();
        tokio::select! {
            () = self.endpoint.online() => {}
            _ = connected.wait_for(|connected| *connected) => {}
        }
    }

    pub(crate) async fn connect(&self, id: PublicKey) -> io::Result<Connection> {
        let relays = self.relays.urls::<Vec<_>>().into_iter();
        let address = EndpointAddr::from_parts(id, relays.map(TransportAddr::Relay));
        let connection = self.endpoint.connect(address, ALPN).await;
        let connection = connection.map_err(io::Error::other)?;
        self.connected.send_replace(true);
        Ok(connection)
    }
}
