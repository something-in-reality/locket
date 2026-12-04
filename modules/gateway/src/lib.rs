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
//!   edge's port and, as `PP2_TYPE_AUTHORITY`, the ingress's name, and is delivered to the
//!   ingress's port on 127.0.0.1, behind that header where the ingress takes one.
//!
//! The edge's own host's TCP ingress needs nothing of the locket: it is served from the start,
//! while the unit's client connects. The locket's iroh relay is such an ingress, reached on 443 by
//! its name, so the hosts reach each other through the edge without the edge's own unit having
//! connected. Every unit a [`Backend`] names resolves to its endpoint in the newest `Declaration`'s
//! topology as each connection arrives. The gateway keeps no state but its certificates, a cache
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
mod tcp;
mod tls;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use client::identity::Report;
use client::net::{Alpn, Backoff};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tracing::warn;

pub use config::{Backend, Config, DnsName, Tcp};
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

    /// Returns the names the edge takes HTTPS for, each needing a certificate; none on a
    /// forwarder.
    pub fn names(&self) -> impl Iterator<Item = &DnsName> {
        self.config.http.keys()
    }

    /// Serves until the newest `Declaration` no longer names the unit: each of `listeners`, the
    /// socket bound to each port of [`Gateway::ports`], with each connection on its own task,
    /// while each certificate of `certificates` is obtained and renewed; and [`TCP`] on the
    /// unit's endpoint, which serves a forwarder's ingress.
    ///
    /// The listeners serve from the start: a TCP ingress of this host's loopback, as the locket's
    /// relay, is reached while the unit's client connects, and with it the locket. The client is
    /// connected from `client`, again after a wait while its failure is transient.
    ///
    /// # Errors
    ///
    /// [`Error::Connect`] if the client fails to connect for a reason that stays.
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
        let (place, connected) = watch::channel(None);
        let edge = edge::Edge::new(Arc::clone(&self.config), configs, connected);
        for (port, listener) in listeners {
            tasks.spawn(edge.clone().listen(port, listener));
        }
        let topology = Arc::new(OnceLock::new());
        let forwarder = tcp::Forwarder::new(Arc::clone(&self.config), Arc::clone(&topology));
        let mut waits = RECONNECT;
        let client = loop {
            let attempt = match client() {
                Ok(builder) => builder.accept(TCP, forwarder.clone()).connect().await,
                Err(error) => Err(error),
            };
            match attempt {
                Ok(client) => break client,
                Err(error) if error.is_transient() => {
                    let wait = waits.next();
                    warn!(error = %Report::new(&error), ?wait, "failed to connect unit `gateway`");
                    tokio::time::sleep(wait).await;
                }
                Err(error) => return Err(Error::Connect(error)),
            }
        };
        // The forwarder's cell is this one's alone, so it is set once, here.
        let _ = topology.set(client.topology());
        place.send_replace(Some(Arc::new(edge::Connected::new(&client))));
        client.closed().await;
        Ok(())
    }
}
