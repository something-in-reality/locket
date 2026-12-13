//! The destination of each connection to a port of the edge, computed as a pure function of the
//! declaration, the edge's host, its ports and the locket's relay.
//!
//! The edge listens on its HTTPS port, its HTTP port and each public port listed in a host's
//! `hostnames`. A port listed by only one hostname belongs to that hostname, and its connections
//! are forwarded unchanged. On a port listed by several hostnames, and on the HTTPS port, each
//! connection is read up to the name in its ClientHello. An app's hostname is terminated, the
//! relay's is passed to the relay's loopback address, and a module's is forwarded; a hostname the
//! port does not serve is rejected.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;

use locket::schema::declaration::Declaration;
use locket::schema::{Hostname, Name};

use crate::edge::Ports;

/// The destination of a connection for a name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Target {
    /// An app's name: TLS is terminated here and each request is sent to the imported
    /// `wasi:http/handler`.
    Terminated,
    /// The connection is passed, with its bytes unchanged, to the relay's loopback address.
    Relay(SocketAddr),
    /// A module's name on this host: a PROXY header, then the bytes, are sent to the loopback
    /// `port`.
    Local {
        /// The name.
        name: String,
        /// The port on this host that the name maps to.
        port: u16,
    },
    /// A module's name on another host: a `CONNECT` for `name:port` is sent through the imported
    /// `wasi:http/handler`, and that host's `reverse-proxy` responds to it.
    Remote {
        /// The name.
        name: String,
        /// The public port the connection reached.
        port: u16,
    },
}

/// How a port of the edge chooses a connection's target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Dispatch<'a> {
    /// The port belongs to one name, and every connection goes to that name's target.
    One(&'a Target),
    /// Each connection is read up to the name in its ClientHello and goes to that name's target.
    Named(&'a BTreeMap<String, Target>),
}

/// The targets of each port of the edge, keyed by name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Routes {
    https: u16,
    ports: BTreeMap<u16, BTreeMap<String, Target>>,
}

impl Routes {
    /// Returns the routes of `declaration` for the edge on `host`, listening on `ports`. Each
    /// app's hostname, and the relay `relay` at its loopback address, are routed on the HTTPS
    /// port; each entry of a host's `hostnames` is routed on each public port it lists.
    pub(crate) fn new(
        declaration: Option<&Declaration>,
        host: &Name,
        ports: Ports,
        relay: Option<(&str, SocketAddr)>,
    ) -> Routes {
        let mut routes: BTreeMap<u16, BTreeMap<String, Target>> = BTreeMap::new();
        let https = routes.entry(ports.https).or_default();
        if let Some((name, address)) = relay {
            https.insert(name.to_ascii_lowercase(), Target::Relay(address));
        }
        let Some(declaration) = declaration else {
            return Routes {
                https: ports.https,
                ports: routes,
            };
        };
        let apps = declaration
            .components
            .values()
            .flat_map(|component| &component.hostnames);
        for name in apps {
            https.insert(name.to_ascii_lowercase(), Target::Terminated);
        }
        for (served, stated) in &declaration.hosts {
            for (name, reached) in &stated.hostnames {
                let name = name.to_ascii_lowercase();
                for (&public, &port) in reached {
                    let target = if served == host {
                        Target::Local {
                            name: name.clone(),
                            port,
                        }
                    } else {
                        Target::Remote {
                            name: name.clone(),
                            port: public,
                        }
                    };
                    routes
                        .entry(public)
                        .or_default()
                        .insert(name.clone(), target);
                }
            }
        }
        Routes {
            https: ports.https,
            ports: routes,
        }
    }

    /// Returns the ports to listen on in addition to the HTTP port: the HTTPS port and each
    /// public port.
    pub(crate) fn ports(&self) -> BTreeSet<u16> {
        self.ports.keys().copied().collect()
    }

    /// Returns how `port` chooses a connection's target, or `None` for a port that no name
    /// lists.
    pub(crate) fn dispatch(&self, port: u16) -> Option<Dispatch<'_>> {
        let named = self.ports.get(&port)?;
        match named.values().collect::<Vec<_>>()[..] {
            [one] if port != self.https => Some(Dispatch::One(one)),
            _ => Some(Dispatch::Named(named)),
        }
    }

    /// Returns the names this edge needs a certificate for: each name it terminates, and the
    /// relay's name.
    pub(crate) fn certified(&self) -> BTreeSet<Hostname> {
        let https = self.ports.get(&self.https).into_iter().flatten();
        https
            .filter(|(_, target)| matches!(target, Target::Terminated | Target::Relay(_)))
            .filter_map(|(name, _)| name.parse().ok())
            .collect()
    }

    /// Returns whether this edge terminates `name` and forwards its requests, as for an app's
    /// name.
    pub(crate) fn terminates(&self, name: &str) -> bool {
        let https = self.ports.get(&self.https);
        let target = https.and_then(|https| https.get(&name.to_ascii_lowercase()));
        target == Some(&Target::Terminated)
    }
}
