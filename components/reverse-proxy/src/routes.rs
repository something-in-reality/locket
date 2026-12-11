//! Where a connection to a port of the edge goes: a pure function of the declaration, the
//! edge's host, its ports and the locket's relay.
//!
//! The edge listens on its HTTPS port, its HTTP port and each public port a host's `hostnames`
//! state. A port one hostname states is that hostname's, and its connections are carried
//! untouched. A port several hostnames state, and the HTTPS port, is read as far as its
//! ClientHello's name: an app's hostname is terminated, the relay's is passed to the relay's
//! loopback address, and a module's is carried; a hostname the port does not serve is refused.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;

use locket::schema::declaration::Declaration;
use locket::schema::{Hostname, Name};

use crate::edge::Ports;

/// Where a connection for a name goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Target {
    /// TLS terminated here, each request handed to the imported `wasi:http/handler`: an app's
    /// name.
    Terminated,
    /// Passed, bytes untouched, to the relay's loopback address.
    Relay(SocketAddr),
    /// A module's name of this host: a PROXY header, then the bytes, to the loopback `port`.
    Local {
        /// The name.
        name: String,
        /// The port of this host it reaches.
        port: u16,
    },
    /// A module's name of another host: a `CONNECT` of `name:port` through the imported
    /// `wasi:http/handler`, which the host's own `reverse-proxy` answers.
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
    /// The port is one name's: every connection goes to its target.
    One(&'a Target),
    /// The port is read as far as its ClientHello's name: each name to its target.
    Named(&'a BTreeMap<String, Target>),
}

/// The targets of each port of the edge, by name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Routes {
    https: u16,
    ports: BTreeMap<u16, BTreeMap<String, Target>>,
}

impl Routes {
    /// Returns the routes of the edge on `host`, listening on `ports`, of `declaration`: each
    /// app's hostname and the relay `relay`, at its loopback address, on the HTTPS port; each of
    /// a host's `hostnames` on each public port it states.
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

    /// Returns the ports listened on beside the HTTP port: the HTTPS port and each public port.
    pub(crate) fn ports(&self) -> BTreeSet<u16> {
        self.ports.keys().copied().collect()
    }

    /// Returns how `port` chooses a connection's target; `None` for a port no name states.
    pub(crate) fn dispatch(&self, port: u16) -> Option<Dispatch<'_>> {
        let named = self.ports.get(&port)?;
        match named.values().collect::<Vec<_>>()[..] {
            [one] if port != self.https => Some(Dispatch::One(one)),
            _ => Some(Dispatch::Named(named)),
        }
    }

    /// Returns the names this edge holds a certificate of: each it terminates, and the relay's.
    pub(crate) fn certified(&self) -> BTreeSet<Hostname> {
        let https = self.ports.get(&self.https).into_iter().flatten();
        https
            .filter(|(_, target)| matches!(target, Target::Terminated | Target::Relay(_)))
            .filter_map(|(name, _)| name.parse().ok())
            .collect()
    }

    /// Returns whether this edge terminates `name` and hands its requests on: an app's name.
    pub(crate) fn terminates(&self, name: &str) -> bool {
        let https = self.ports.get(&self.https);
        let target = https.and_then(|https| https.get(&name.to_ascii_lowercase()));
        target == Some(&Target::Terminated)
    }
}
