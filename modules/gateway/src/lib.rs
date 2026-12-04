//! The locket's edge: HTTPS and TCP from outside the locket to the units and loopback ports each
//! host's ingress states.
//!
//! [`Gateway`] is the program `locket-gateway`, the unit `gateway` of each host its NixOS module
//! runs on. It reads one [`Config`], a file in its host's system, and plays the part the
//! topology gives it:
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
//! Every unit a [`Backend`] names resolves to its endpoint in the newest `Declaration`'s topology
//! as each connection arrives. The gateway keeps no state but its certificates, a cache in its
//! state directory: lost, they are issued again.
//!
//! The library holds no process-wide state: `main` reads the configuration and the unit's
//! credential, binds the ports and names the state directory, and hands each to [`Gateway`].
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
//! let config = Config::read("/etc/locket-gateway.json")?;
//! let gateway = Gateway::connect(Client::from_systemd()?, config).await?;
//! let mut listeners = BTreeMap::new();
//! for port in gateway.ports() {
//!     listeners.insert(port, TcpListener::bind(("::", port)).await?);
//! }
//! let certificates = Certificates::acme(gateway.names(), "/var/lib/locket-gateway".as_ref());
//! gateway.serve(listeners, certificates).await;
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

use client::Client;
use client::identity::EndpointId;
use client::net::Alpn;
use tokio::net::TcpListener;
use tokio::task::JoinSet;

pub use config::{Backend, Config, DnsName, Tcp};
pub use error::{Error, Result};
pub use tls::Certificates;

/// The protocol of a request the edge forwards to the unit that answers its name: HTTP/1.1 on
/// one bidirectional stream per request.
pub const HTTP: Alpn = Alpn::from_static("locket/http/1");

/// The protocol of a TCP connection the edge forwards to the forwarder of its ingress's host: one
/// bidirectional stream per connection, opening with its PROXY protocol version 2 header.
pub const TCP: Alpn = Alpn::from_static("locket/tcp/1");

/// The unit `gateway` of a host: the edge, or a forwarder, by whether [`Config::edge`] names it.
#[derive(Debug)]
pub struct Gateway {
    client: Client,
    config: Arc<Config>,
    edge: bool,
}

impl Gateway {
    /// Connects the unit's client from `client`, serving [`TCP`] as a forwarder, and returns the
    /// gateway of `config`: the edge if [`Config::edge`] is this unit.
    ///
    /// # Errors
    ///
    /// [`Error::Connect`] if the client fails to connect.
    pub async fn connect(client: client::Builder, config: Config) -> Result<Gateway> {
        let config = Arc::new(config);
        let topology = Arc::new(OnceLock::new());
        let forwarder = tcp::Forwarder::new(Arc::clone(&config), Arc::clone(&topology));
        let client = client.accept(TCP, forwarder).connect().await;
        let client = client.map_err(Error::Connect)?;
        // The forwarder's cell is this one's alone, so it is set once, here.
        let _ = topology.set(client.topology());
        let edge = config.edge.resolve(&client.topology().borrow());
        let edge = edge == Some(EndpointId::from(client.id()));
        Ok(Gateway {
            client,
            config,
            edge,
        })
    }

    /// Returns the ports the edge binds: 80, 443 and each TCP ingress's; none on a forwarder.
    #[must_use]
    pub fn ports(&self) -> BTreeSet<u16> {
        if self.edge {
            self.config.ports()
        } else {
            BTreeSet::new()
        }
    }

    /// Returns the names the edge takes HTTPS for, each needing a certificate; none on a
    /// forwarder.
    pub fn names(&self) -> impl Iterator<Item = &DnsName> {
        self.config.http.keys().filter(|_| self.edge)
    }

    /// Serves until the newest `Declaration` no longer names the unit: each of `listeners`, the
    /// socket bound to each port of [`Gateway::ports`], with each connection on its own task,
    /// while each certificate of `certificates` is obtained and renewed.
    pub async fn serve(self, listeners: BTreeMap<u16, TcpListener>, certificates: Certificates) {
        let (configs, states) = certificates.into_parts();
        let mut tasks = JoinSet::new();
        for (name, state) in states {
            tasks.spawn(tls::obtain(name, state));
        }
        let edge = edge::Edge::new(&self.client, Arc::clone(&self.config), configs);
        for (port, listener) in listeners {
            tasks.spawn(edge.clone().listen(port, listener));
        }
        self.client.closed().await;
    }
}
