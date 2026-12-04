//! The locket's edge: HTTPS and TCP from outside the locket to the units and loopback ports each
//! host's ingress states.
//!
//! [`Gateway`] is the program `locket-gateway`, the unit `gateway` of each host its NixOS module
//! runs on. It reads one [`Config`], a file in its host's system, which makes it one of two:
//!
//! - The edge, the host that sets `locket.gateway.enable`, binds 80, 443 and each TCP ingress's
//!   port ([`Gateway::ports`]). On 443 it terminates TLS for each HTTP ingress name with a
//!   certificate by ACME ([`Certificates`]) and forwards each request as HTTP/1.1, on one
//!   bidirectional stream, to the unit the name's ingress states, on [`HTTP`], with `Forwarded`
//!   naming the client. Port 80 redirects to HTTPS. A TCP ingress with `implicit-tls` is routed
//!   by its ClientHello's name, untouched; a plain one by its port alone. Each goes to the
//!   forwarder of its host on [`TCP`], or, for the edge's own host, to its loopback port.
//! - A forwarder, on every other host with a TCP ingress, serves [`TCP`] to the edge's unit
//!   alone: each stream opens with a PROXY protocol version 2 header naming the client, the
//!   edge's port and, as `PP2_TYPE_AUTHORITY`, the ingress's name, and is delivered behind that
//!   header to the ingress's port on 127.0.0.1, which trusts it there.
//!
//! The edge that states [`Config::relay`] runs the locket's relay, iroh's relay server, in its
//! own process: reached on 443 by its name, with its QUIC address discovery on its UDP port and
//! iroh's captive portal answer on 80, under the edge's certificate of the name, admitting the
//! locket's principals alone ([`Gateway::serve`]). The edge serves from the start, while its
//! unit's client connects through that relay; what needs nothing of the locket, the relay and
//! the edge's own host's TCP ingress, is reached meanwhile. Every unit a [`Backend`] names
//! resolves to its endpoint in the newest `Declaration`'s topology as each connection arrives. The gateway keeps no state but its certificates, a cache
//! in its state directory: lost, they are issued again.
//!
//! The library holds no process-wide state: `main` reads the configuration, binds the ports,
//! names the state directory and the unit's credential, and hands each to [`Gateway`].
//!
//! # Examples
//!
//! ```no_run
//! use std::collections::BTreeMap;
//!
//! use client::Client;
//! use gateway::{Certificates, Config, Gateway};
//! use tokio::net::TcpListener;
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let gateway = Gateway::new(Config::read("/etc/locket-gateway.json")?);
//! let mut listeners = BTreeMap::new();
//! for port in gateway.ports() {
//!     listeners.insert(port, TcpListener::bind(("::", port)).await?);
//! }
//! let certificates = Certificates::acme(gateway.names(), "/var/lib/locket-gateway".as_ref());
//! gateway.serve(Client::from_systemd, listeners, certificates).await?;
//! # Ok(())
//! # }
//! ```

mod config;
mod edge;
mod error;
mod relay;
mod tcp;
mod tls;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use client::identity::Report;
use client::net::{Alpn, Backoff};
use iroh_relay::server::Server;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tracing::warn;

pub use config::{Backend, Config, DnsName, Relay, Tcp};
pub use error::{Error, Result};
pub use tls::Certificates;

/// The protocol of a request the edge forwards to the unit that answers its name: HTTP/1.1 on
/// one bidirectional stream per request.
pub const HTTP: Alpn = Alpn::from_static("locket/http/1");

/// The protocol of a TCP connection the edge forwards to the forwarder of its ingress's host: one
/// bidirectional stream per connection, opening with its PROXY protocol version 2 header.
pub const TCP: Alpn = Alpn::from_static("locket/tcp/1");

/// The unit `gateway` of a host: the edge, or a forwarder, by whether [`Config::edge`] names
/// another unit.
#[derive(Debug)]
pub struct Gateway {
    config: Arc<Config>,
}

/// The waits between attempts to connect the unit's client while its failure is transient.
const RECONNECT: Backoff = Backoff::new(Duration::from_secs(1), Duration::from_secs(60));

impl Gateway {
    /// Returns the gateway of `config`.
    #[must_use]
    pub fn new(config: Config) -> Gateway {
        Gateway {
            config: Arc::new(config),
        }
    }

    /// Returns the ports the edge binds: 80, 443 and each TCP ingress's; none on a forwarder.
    #[must_use]
    pub fn ports(&self) -> BTreeSet<u16> {
        self.config.ports()
    }

    /// Returns the names the edge takes HTTPS for, each needing a certificate: each HTTP
    /// ingress name and the relay's; none on a forwarder.
    pub fn names(&self) -> impl Iterator<Item = &DnsName> {
        let relay = self.config.relay.as_ref().map(|relay| &relay.name);
        self.config.http.keys().chain(relay)
    }

    /// Serves until the newest `Declaration` no longer names the unit: each of `listeners`, the
    /// socket bound to each port of [`Gateway::ports`], with each connection on its own task,
    /// while each certificate of `certificates` is obtained and renewed; [`TCP`] on the unit's
    /// endpoint, which serves a forwarder's ingress; and on the edge that runs it, the locket's
    /// relay ([`Config::relay`]).
    ///
    /// The relay is iroh's relay server in this process: its HTTPS on a port of 127.0.0.1, which
    /// the edge passes each connection to 443 for the relay's name to, and its QUIC address
    /// discovery on the relay's UDP port, both under the edge's certificate of the name. It
    /// admits an endpoint by the unit's client's [`Admission::relays`](client::control::admission::Admission::relays),
    /// a principal of the newest `Declaration` or an operator whose relay auth token is the
    /// locket key's signature over its id, and the unit itself and the store hosts its credential
    /// names, through which the client connects.
    ///
    /// Everything serves from the start, while the client connects: the client is built by
    /// `client` and connected again after a wait on any failure.
    ///
    /// # Errors
    ///
    /// [`Error::Relay`] if the relay cannot start, and [`Error::Stopped`] once it stops.
    pub async fn serve(
        self,
        mut client: impl FnMut() -> client::Result<client::Builder>,
        listeners: BTreeMap<u16, TcpListener>,
        certificates: Certificates,
    ) -> Result<()> {
        let (configs, states) = certificates.into_parts();
        let mut tasks = JoinSet::new();
        for (name, state) in states {
            tasks.spawn(tls::obtain(name, state));
        }
        let mut waits = RECONNECT;
        let mut builder = build(&mut client, &mut waits).await;
        let (place, connected) = watch::channel(None);
        let mut relay = match &self.config.relay {
            Some(relay) => {
                let tls = configs
                    .get(&relay.name)
                    .expect("the relay's name has a certificate");
                let principals = relay::Principals::new(builder.credential(), connected.clone());
                let server = relay::spawn(relay, tls, principals).await;
                Some(server.map_err(Error::Relay)?)
            }
            None => None,
        };
        let https = relay.as_ref().and_then(Server::https_addr);
        let config = Arc::clone(&self.config);
        let edge = edge::Edge::new(config, configs, https.map(|at| at.port()), connected);
        for (port, listener) in listeners {
            tasks.spawn(edge.clone().listen(port, listener));
        }
        let topology = Arc::new(OnceLock::new());
        let forwarder = tcp::Forwarder::new(Arc::clone(&self.config), Arc::clone(&topology));
        let unit = async {
            let client = loop {
                match builder.accept(TCP, forwarder.clone()).connect().await {
                    Ok(client) => break client,
                    Err(error) => {
                        let wait = waits.next();
                        warn!(error = %Report::new(&error), ?wait, "failed to connect unit `gateway`");
                        tokio::time::sleep(wait).await;
                        builder = build(&mut client, &mut waits).await;
                    }
                }
            };
            // The forwarder's cell is this one's alone, so it is set once, here.
            let _ = topology.set(client.topology());
            place.send_replace(Some(Arc::new(edge::Connected::new(&client))));
            client.closed().await;
        };
        let Some(relay) = &mut relay else {
            unit.await;
            return Ok(());
        };
        tokio::select! {
            () = unit => Ok(()),
            stopped = relay.join() => Err(Error::Stopped(stopped.ok().and_then(Result::err))),
        }
    }
}

/// Returns the builder of the unit's client from `client`, again after a wait from `waits` while
/// it fails, as while its credential cannot be read.
async fn build(
    client: &mut impl FnMut() -> client::Result<client::Builder>,
    waits: &mut Backoff,
) -> client::Builder {
    loop {
        match client() {
            Ok(builder) => return builder,
            Err(error) => {
                let wait = waits.next();
                warn!(error = %Report::new(&error), ?wait, "failed to build unit `gateway`'s client");
                tokio::time::sleep(wait).await;
            }
        }
    }
}
