//! Where a connection to a port of the edge goes: a pure function of the declaration, the
//! edge's host, its ports and the locket's relay.
//!
//! The edge listens on its HTTPS port, its HTTP port and each public port a host's `network`
//! states. A port one name states is that name's, and its connections are carried untouched. A
//! port several names state, and the HTTPS port, is read as far as its ClientHello's name: an
//! app's name is terminated, the relay's is passed to the relay's loopback address, and a
//! module's is carried; a name the port does not serve is refused.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;

use locket::schema::Name;
use locket::schema::declaration::Declaration;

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
    /// app's name and the relay `relay`, at its loopback address, on the HTTPS port; each name of
    /// a host's `network` on each public port it states.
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
    pub(crate) fn certified(&self) -> BTreeSet<String> {
        let https = self.ports.get(&self.https).into_iter().flatten();
        https
            .filter(|(_, target)| matches!(target, Target::Terminated | Target::Relay(_)))
            .map(|(name, _)| name.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use locket::schema::declaration::{Built, Component, Grants, Host, Platform, Source, World};
    use locket::schema::identity::{Root, Seed};
    use locket::schema::nix::{Derivation, StorePath};

    use super::*;

    const PORTS: Ports = Ports {
        https: 443,
        http: 80,
    };

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    fn host(network: &[(&str, &[(u16, u16)])]) -> Host {
        let root = Seed::<Root>::from_hex(&"07".repeat(32)).expect("a seed");
        Host {
            id: root.child(&name("home")).child(&name("exeter")).id(),
            platform: Platform::Aarch64Linux,
            system: None,
            machine: None,
            objects: None,
            hostnames: network
                .iter()
                .map(|&(served, ports)| (served.to_owned(), ports.iter().copied().collect()))
                .collect(),
        }
    }

    /// `edge` serves the app `site` and the module name `mail.example.org` on 443 and 25; `york`
    /// serves `git.example.org` on 22 and 443.
    /// holds.
    fn declaration() -> Declaration {
        let site = Component {
            source: Source::Store(Built {
                path: StorePath("/nix/store/1b5mx3nqzqvzkl2x6a2rld8hs0m2d3gx-site".into()),
                derivation: Derivation {
                    path: StorePath("/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-site.drv".into()),
                    platform: Platform::Aarch64Linux,
                },
            }),
            world: World::default(),
            hosts: vec![name("edge")],
            hostnames: vec!["Example.org".into()],
            settings: BTreeMap::new(),
            grants: Grants::default(),
            memory: 0,
        };
        Declaration {
            locket: name("home"),
            serial: 1,
            hosts: BTreeMap::from([
                (
                    name("edge"),
                    host(&[("mail.example.org", &[(443, 10443), (25, 10025)])]),
                ),
                (
                    name("york"),
                    host(&[("git.example.org", &[(22, 2222), (443, 3443)])]),
                ),
            ]),
            logs: Vec::new(),
            objects: Vec::new(),
            builders: Vec::new(),
            edges: vec![name("edge")],
            components: BTreeMap::from([(name("site"), site)]),
            topics: BTreeMap::new(),
        }
    }

    fn routes() -> Routes {
        let relay = "127.0.0.1:7843".parse().expect("an address");
        Routes::new(
            Some(&declaration()),
            &name("edge"),
            PORTS,
            Some(("relay.example.org", relay)),
        )
    }

    #[test]
    fn a_port_one_name_states_is_that_name_s_and_its_host_s_is_carried_to_its_loopback_port() {
        let routes = routes();
        let local = Target::Local {
            name: "mail.example.org".into(),
            port: 10025,
        };
        assert_eq!(routes.dispatch(25), Some(Dispatch::One(&local)));
        let remote = Target::Remote {
            name: "git.example.org".into(),
            port: 22,
        };
        assert_eq!(routes.dispatch(22), Some(Dispatch::One(&remote)));
        assert_eq!(routes.dispatch(8080), None);
    }

    #[test]
    fn the_https_port_is_read_by_name_for_apps_the_relay_and_modules_and_the_http_port_is_none() {
        let routes = routes();
        let Some(Dispatch::Named(named)) = routes.dispatch(443) else {
            panic!("443 is read by name");
        };
        assert_eq!(named["example.org"], Target::Terminated);
        assert_eq!(
            named["relay.example.org"],
            Target::Relay("127.0.0.1:7843".parse().expect("an address"))
        );
        assert_eq!(
            named["mail.example.org"],
            Target::Local {
                name: "mail.example.org".into(),
                port: 10443
            }
        );
        assert_eq!(
            named["git.example.org"],
            Target::Remote {
                name: "git.example.org".into(),
                port: 443
            }
        );
        assert_eq!(routes.ports(), [22, 25, 443].into());
        assert_eq!(
            routes.certified(),
            ["example.org".to_owned(), "relay.example.org".to_owned()].into()
        );
    }

    #[test]
    fn with_no_declaration_the_https_port_serves_the_relay_alone() {
        let routes = Routes::new(None, &name("edge"), PORTS, None);
        assert_eq!(routes.ports(), [443].into());
        assert_eq!(routes.certified(), BTreeSet::new());
    }
}
