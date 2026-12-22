//! What the edges serve, computed from the declaration alone: the public ports and what each
//! port's hostnames reach ([`Table`]), the host that orders the certificates ([`orderer`]), the
//! hosts that hold a certificate's key ([`holders`]), and the host where the host software's
//! proxy reaches the internet ([`exit`]), each [`Destination`] a unit of a host's software may
//! reach through it, and whether an address is [`local`].
//!
//! The `locket` command refuses a declaration whose table has a [`Conflict`], and `edge` serves
//! the table of each declaration it applies.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::declaration::{Declaration, Forward, Tls};
use crate::{Hostname, Name, ParseError};

/// The component of locket's that faces the internet, and the only one with sockets.
pub const EDGE: Name = Name::from_static("edge");

/// The port of the edge's redirect to HTTPS, which no hostname may be served on.
pub const HTTP: u16 = 80;

/// The port on which each app's hostnames are served.
pub const HTTPS: u16 = 443;

/// The public ports the edges serve, each with what it serves. Port [`HTTP`] is not in the table:
/// every edge serves it, with a redirect to HTTPS for each hostname of the table.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Table {
    /// Each public port, with what it serves.
    pub ports: BTreeMap<u16, Port>,
}

/// What a public port serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Port {
    /// Hostnames, each connection to the one its ClientHello names.
    Named(BTreeMap<Hostname, Route>),
    /// One hostname, whose connections the edge forwards without reading them.
    Raw(Hostname, Forwarded),
}

/// Where a connection to a hostname of a [`Port::Named`] goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// The app that serves the hostname, by name, which the edge sends each request to through
    /// `locket:kernel/apps`, with TLS ended at the edge.
    App(Name),
    /// A port of the host whose modules serve the hostname.
    Forward(Forwarded),
}

/// A port of the host whose modules serve a hostname, and how the edge forwards to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forwarded {
    /// The host.
    pub host: Name,
    /// Its port, and how the edge forwards to it.
    pub forward: Forward,
}

/// Why the hostnames of a declaration do not form a [`Table`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Conflict {
    /// A hostname is served by two apps, by two hosts, or by an app and a host.
    #[error("`{0}` is served twice")]
    Twice(Hostname),
    /// A hostname is served on port 80, which is the edge's redirect to HTTPS.
    #[error("`{0}` is served on port 80, which is the edge's redirect to HTTPS")]
    Redirect(Hostname),
    /// A port serves a hostname raw and another hostname too: the edge reads nothing of a raw
    /// connection, so a raw port has one hostname.
    #[error("port {port} serves `{name}` raw, and another hostname")]
    Shared {
        /// The port.
        port: u16,
        /// The hostname served raw.
        name: Hostname,
    },
}

impl Table {
    /// Returns the table of `declaration`: port [`HTTPS`] for each app's hostname, and each
    /// public port of each hostname that a host's modules serve.
    ///
    /// # Errors
    ///
    /// Returns [`Conflict::Twice`] for a hostname served twice, [`Conflict::Redirect`] for a
    /// hostname served on port [`HTTP`], and [`Conflict::Shared`] for a port that serves a
    /// hostname raw and any other hostname.
    pub fn of(declaration: &Declaration) -> Result<Table, Conflict> {
        let mut served = BTreeSet::new();
        let mut once = |name: &Hostname| {
            served
                .insert(name.clone())
                .then_some(())
                .ok_or_else(|| Conflict::Twice(name.clone()))
        };
        let mut entries = Vec::new();
        for (app, component) in &declaration.components {
            for name in &component.hostnames {
                once(name)?;
                entries.push((HTTPS, name.clone(), Route::App(app.clone())));
            }
        }
        for (host, declared) in &declaration.hosts {
            for (name, ports) in &declared.serve {
                once(name)?;
                for (&public, &forward) in ports {
                    if public == HTTP {
                        return Err(Conflict::Redirect(name.clone()));
                    }
                    let host = host.clone();
                    let route = Route::Forward(Forwarded { host, forward });
                    entries.push((public, name.clone(), route));
                }
            }
        }
        let mut ports = BTreeMap::new();
        for (public, name, route) in entries {
            let shared = || Conflict::Shared {
                port: public,
                name: name.clone(),
            };
            match (ports.entry(public), route) {
                (Entry::Vacant(vacant), Route::Forward(forwarded))
                    if forwarded.forward.tls == Tls::Raw =>
                {
                    vacant.insert(Port::Raw(name, forwarded));
                }
                (Entry::Vacant(vacant), route) => {
                    vacant.insert(Port::Named(BTreeMap::from([(name, route)])));
                }
                (Entry::Occupied(mut occupied), route) => {
                    let raw = matches!(&route, Route::Forward(forwarded) if forwarded.forward.tls == Tls::Raw);
                    match occupied.get_mut() {
                        Port::Named(names) if !raw => {
                            names.insert(name, route);
                        }
                        Port::Named(_) => return Err(shared()),
                        Port::Raw(raw, _) => {
                            return Err(Conflict::Shared {
                                port: public,
                                name: raw.clone(),
                            });
                        }
                    }
                }
            }
        }
        Ok(Table { ports })
    }

    /// Returns each hostname the table serves.
    pub fn names(&self) -> BTreeSet<&Hostname> {
        self.ports
            .values()
            .flat_map(|port| match port {
                Port::Named(names) => names.keys().collect::<Vec<_>>(),
                Port::Raw(name, _) => vec![name],
            })
            .collect()
    }
}

/// The item that holds the orderer's ACME account key, as PKCS #8 in PEM, sealed to the
/// [`orderer`]'s edge.
pub const ACCOUNT_KEY: &str = "account-key";

/// Returns the item that holds the key of the certificate of `name`, `key:<name>`, sealed to the
/// edge of each of its [`holders`].
#[must_use]
pub fn certificate_key(name: &Hostname) -> String {
    format!("key:{name}")
}

/// Returns the orderer: the first edge of `declaration`, which orders every certificate and
/// answers every ACME challenge. `None` for a locket with no edge.
pub fn orderer(declaration: &Declaration) -> Option<&Name> {
    declaration.edges.first()
}

/// Returns the hosts that hold the key of the certificate of `name`: every edge, which serves
/// the name, and the host whose modules serve it, which receives it as files.
pub fn holders<'a>(declaration: &'a Declaration, name: &Hostname) -> BTreeSet<&'a Name> {
    let server = (declaration.hosts.iter())
        .filter(|(_, host)| host.serve.contains_key(name))
        .map(|(host, _)| host);
    declaration.edges.iter().chain(server).collect()
}

/// Returns the host where the proxy of the host software of `from` reaches the internet: `from`
/// if it is an edge, otherwise the first edge. `None` for a locket with no edge.
pub fn exit<'a>(declaration: &'a Declaration, from: &Name) -> Option<&'a Name> {
    let edges = &declaration.edges;
    edges.iter().find(|edge| *edge == from).or(edges.first())
}

/// A destination on the internet of the proxy for host software: a DNS name or an IP address, and
/// a port. It is written `<host>:<port>`, an IPv6 address in brackets, as the authority of an HTTP
/// `CONNECT` request (RFC 9110 §9.3.6).
///
/// # Examples
///
/// ```
/// use schema::edge::Destination;
///
/// let github: Destination = "API.github.com:443".parse()?;
/// assert_eq!(github, Destination::new("api.github.com", 443));
/// assert_eq!(github.to_string(), "api.github.com:443");
/// let v6: Destination = "[2001:db8::1]:25".parse()?;
/// assert_eq!(v6.host, "2001:db8::1");
/// for refused in ["api.github.com", "user@api.github.com:443", ":443", "a b:443"] {
///     assert!(refused.parse::<Destination>().is_err(), "{refused}");
/// }
/// # Ok::<(), schema::ParseError>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct Destination {
    /// The DNS name, in lowercase, or the IP address, without brackets.
    pub host: String,
    /// The port.
    pub port: u16,
}

impl Destination {
    /// Returns the destination of `host`, a DNS name in any case or an IP address with or without
    /// brackets, and `port`. An address is written as the standard library writes it.
    pub fn new(host: &str, port: u16) -> Destination {
        let bare = host
            .strip_prefix('[')
            .and_then(|inner| inner.strip_suffix(']'));
        let host = bare.unwrap_or(host);
        let host = match host.parse::<IpAddr>() {
            Ok(address) => address.to_string(),
            Err(_) => host.to_ascii_lowercase(),
        };
        Destination { host, port }
    }
}

impl fmt::Display for Destination {
    /// Writes `<host>:<port>`, an IPv6 address in brackets.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.host.parse::<IpAddr>() {
            Ok(IpAddr::V6(address)) => write!(f, "[{address}]:{}", self.port),
            _ => write!(f, "{}:{}", self.host, self.port),
        }
    }
}

impl FromStr for Destination {
    type Err = ParseError;

    /// Parses `<host>:<port>`, whose host is a DNS name or an IP address, an IPv6 address in
    /// brackets.
    fn from_str(text: &str) -> Result<Destination, ParseError> {
        let invalid = || ParseError::new("destination `<host>:<port>`", text);
        let authority: http::uri::Authority =
            text.parse().map_err(|error| invalid().with_source(error))?;
        let port = authority.port_u16().filter(|_| !text.contains('@'));
        let destination = Destination::new(authority.host(), port.ok_or_else(invalid)?);
        let named = destination.host.parse::<Hostname>().is_ok();
        if !(named || destination.host.parse::<IpAddr>().is_ok()) {
            return Err(invalid());
        }
        Ok(destination)
    }
}

/// Returns whether `address` is local: an address of the host itself, of the networks it is on,
/// or of no single host, which no request to the internet reaches. `edge` refuses to connect to
/// a local address, and no DNS record names one.
///
/// An address is local if it is in a network of [`LOCAL_V4`] or [`LOCAL_V6`] and not one of the
/// exceptions in [`GLOBAL_V4`] or [`GLOBAL_V6`]: the networks of IANA's IPv4 and IPv6
/// special-purpose address registries that are not globally reachable, and multicast. An IPv6
/// address that embeds an IPv4 address (IPv4-mapped, IPv4-compatible, the loopback and
/// unspecified addresses, or NAT64's well-known prefix `64:ff9b::/96`) is local if that address
/// is.
pub fn local(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => local_v4(address),
        IpAddr::V6(address) => match embedded(address) {
            Some(embedded) => local_v4(embedded),
            None => {
                let within = |&(network, length): &(Ipv6Addr, u32)| {
                    let mask = u128::MAX.checked_shl(128 - length).unwrap_or(0);
                    (address.to_bits() & mask) == network.to_bits()
                };
                LOCAL_V6.iter().any(within) && !GLOBAL_V6.iter().any(within)
            }
        },
    }
}

/// The IPv4 networks that are [`local`], each as its first address and prefix length: those of
/// IANA's IPv4 special-purpose address registry that are not globally reachable but the
/// documentation networks (RFC 5737) and benchmarking's (`198.18.0.0/15`, RFC 2544), and
/// multicast (`224.0.0.0/4`).
pub const LOCAL_V4: [(Ipv4Addr, u32); 10] = [
    (Ipv4Addr::new(0, 0, 0, 0), 8),
    (Ipv4Addr::new(10, 0, 0, 0), 8),
    (Ipv4Addr::new(100, 64, 0, 0), 10),
    (Ipv4Addr::new(127, 0, 0, 0), 8),
    (Ipv4Addr::new(169, 254, 0, 0), 16),
    (Ipv4Addr::new(172, 16, 0, 0), 12),
    (Ipv4Addr::new(192, 0, 0, 0), 24),
    (Ipv4Addr::new(192, 168, 0, 0), 16),
    (Ipv4Addr::new(224, 0, 0, 0), 4),
    (Ipv4Addr::new(240, 0, 0, 0), 4),
];

/// The IPv4 networks within [`LOCAL_V4`] that the registry lists as globally reachable: the
/// anycast addresses of PCP and of TURN.
pub const GLOBAL_V4: [(Ipv4Addr, u32); 2] = [
    (Ipv4Addr::new(192, 0, 0, 9), 32),
    (Ipv4Addr::new(192, 0, 0, 10), 32),
];

/// The IPv6 networks that are [`local`], besides those that embed an IPv4 address: those of
/// IANA's IPv6 special-purpose address registry that are not globally reachable but the
/// documentation prefixes (`2001:db8::/32`, `3fff::/20`), and multicast (`ff00::/8`).
pub const LOCAL_V6: [(Ipv6Addr, u32); 8] = [
    (Ipv6Addr::new(0x64, 0xff9b, 1, 0, 0, 0, 0, 0), 48),
    (Ipv6Addr::new(0x100, 0, 0, 0, 0, 0, 0, 0), 64),
    (Ipv6Addr::new(0x100, 0, 0, 1, 0, 0, 0, 0), 64),
    (Ipv6Addr::new(0x2001, 0, 0, 0, 0, 0, 0, 0), 23),
    (Ipv6Addr::new(0x5f00, 0, 0, 0, 0, 0, 0, 0), 16),
    (Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0), 7),
    (Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0), 10),
    (Ipv6Addr::new(0xff00, 0, 0, 0, 0, 0, 0, 0), 8),
];

/// The IPv6 networks within [`LOCAL_V6`] that the registry lists as globally reachable: the
/// anycast addresses of PCP, TURN and DNS-SD's SRP, AMT, AS112, ORCHIDv2 and drone remote ID.
pub const GLOBAL_V6: [(Ipv6Addr, u32); 7] = [
    (Ipv6Addr::new(0x2001, 1, 0, 0, 0, 0, 0, 1), 128),
    (Ipv6Addr::new(0x2001, 1, 0, 0, 0, 0, 0, 2), 128),
    (Ipv6Addr::new(0x2001, 1, 0, 0, 0, 0, 0, 3), 128),
    (Ipv6Addr::new(0x2001, 3, 0, 0, 0, 0, 0, 0), 32),
    (Ipv6Addr::new(0x2001, 4, 0x112, 0, 0, 0, 0, 0), 48),
    (Ipv6Addr::new(0x2001, 0x20, 0, 0, 0, 0, 0, 0), 28),
    (Ipv6Addr::new(0x2001, 0x30, 0, 0, 0, 0, 0, 0), 28),
];

/// Returns whether the IPv4 address `address` is [`local`].
fn local_v4(address: Ipv4Addr) -> bool {
    let within = |&(network, length): &(Ipv4Addr, u32)| {
        let mask = u32::MAX.checked_shl(32 - length).unwrap_or(0);
        (address.to_bits() & mask) == network.to_bits()
    };
    LOCAL_V4.iter().any(within) && !GLOBAL_V4.iter().any(within)
}

/// Returns the IPv4 address embedded in `address`, if it is IPv4-mapped, IPv4-compatible
/// (including the loopback and unspecified addresses) or in NAT64's well-known prefix.
fn embedded(address: Ipv6Addr) -> Option<Ipv4Addr> {
    const NAT64: [u16; 6] = [0x64, 0xff9b, 0, 0, 0, 0];
    if address.segments()[..6] == NAT64 {
        let [.., a, b, c, d] = address.octets();
        return Some(Ipv4Addr::new(a, b, c, d));
    }
    address.to_ipv4()
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use proptest::collection::{btree_map, vec};
    use proptest::prelude::*;
    use proptest::sample::{Index, select};

    use super::*;
    use crate::test::{CLOUD, GUEST, HOSTNAME, LAPTOP, SITE, declaration};

    /// The hostname that the modules of `guest` serve.
    const MAIL: Hostname = Hostname::from_static("mail.example.org");

    /// Returns a forward to `port` of a host's loopback, with TLS ended at `tls` and a PROXY
    /// header.
    fn forward(port: u16, tls: Tls) -> Forward {
        Forward {
            port,
            tls,
            proxy: true,
        }
    }

    /// Returns the canonical declaration with `guest` serving [`MAIL`] on `ports`.
    fn serving(ports: &[(u16, Forward)]) -> Declaration {
        let mut declaration = declaration();
        let guest = declaration.hosts.get_mut(&GUEST).expect("the guest");
        guest.serve.insert(MAIL, ports.iter().copied().collect());
        declaration
    }

    #[test]
    fn an_apps_hostname_is_served_on_443_by_the_app() {
        let table = Table::of(&declaration()).expect("a table");
        let named = BTreeMap::from([(HOSTNAME, Route::App(SITE))]);
        assert_eq!(table.ports, BTreeMap::from([(HTTPS, Port::Named(named))]));
    }

    #[test]
    fn a_modules_port_is_forwarded_to_its_host_beside_the_apps() {
        let imap = forward(1993, Tls::Terminate);
        let smtp = forward(25, Tls::Raw);
        let relay = forward(7843, Tls::Passthrough);
        let table = Table::of(&serving(&[(993, imap), (25, smtp), (443, relay)]));
        let to = |forward| Forwarded {
            host: GUEST,
            forward,
        };
        let named = |routes: &[(Hostname, Route)]| Port::Named(routes.iter().cloned().collect());
        let expected = BTreeMap::from([
            (25, Port::Raw(MAIL, to(smtp))),
            (
                443,
                named(&[
                    (HOSTNAME, Route::App(SITE)),
                    (MAIL, Route::Forward(to(relay))),
                ]),
            ),
            (993, named(&[(MAIL, Route::Forward(to(imap)))])),
        ]);
        assert_eq!(table.map(|table| table.ports), Ok(expected));
    }

    #[test]
    fn a_hostname_is_served_once() {
        let mut declaration = serving(&[(993, forward(1993, Tls::Terminate))]);
        let laptop = declaration.hosts.get_mut(&LAPTOP).expect("the laptop");
        laptop.serve.insert(MAIL, BTreeMap::new());
        assert_eq!(Table::of(&declaration), Err(Conflict::Twice(MAIL)));
        let mut declaration = serving(&[]);
        let guest = declaration.hosts.get_mut(&GUEST).expect("the guest");
        guest.serve.insert(HOSTNAME, BTreeMap::new());
        assert_eq!(Table::of(&declaration), Err(Conflict::Twice(HOSTNAME)));
    }

    #[test]
    fn port_80_is_the_edges_redirect() {
        let declaration = serving(&[(HTTP, forward(8080, Tls::Raw))]);
        assert_eq!(Table::of(&declaration), Err(Conflict::Redirect(MAIL)));
    }

    #[test]
    fn a_raw_port_serves_one_hostname() {
        let declaration = serving(&[(443, forward(10443, Tls::Raw))]);
        assert_matches!(
            Table::of(&declaration),
            Err(Conflict::Shared { port: 443, .. })
        );
        let mut declaration = serving(&[(25, forward(25, Tls::Raw))]);
        let laptop = declaration.hosts.get_mut(&LAPTOP).expect("the laptop");
        let other = Hostname::from_static("other.example.org");
        let passthrough = BTreeMap::from([(25, forward(10025, Tls::Passthrough))]);
        laptop.serve.insert(other, passthrough);
        assert_eq!(
            Table::of(&declaration),
            Err(Conflict::Shared {
                port: 25,
                name: MAIL
            })
        );
    }

    #[test]
    fn the_table_serves_each_hostname_of_its_ports() {
        let table = Table::of(&serving(&[(25, forward(25, Tls::Raw))])).expect("a table");
        assert_eq!(table.names(), BTreeSet::from([&HOSTNAME, &MAIL]));
    }

    /// Returns a strategy of three hostnames, so that two servers often share one.
    fn pooled() -> impl Strategy<Value = Hostname> {
        select(vec![
            HOSTNAME,
            MAIL,
            Hostname::from_static("other.example.org"),
        ])
    }

    /// Returns a strategy of a host's ports for a hostname: public ports other than 80, each
    /// forwarded with TLS ended at the edge or passed through.
    fn ports() -> impl Strategy<Value = BTreeMap<u16, Forward>> {
        let tls = select(vec![Tls::Terminate, Tls::Passthrough]);
        let forward = (any::<u16>(), tls, any::<bool>()).prop_map(|(port, tls, proxy)| Forward {
            port,
            tls,
            proxy,
        });
        btree_map(select(vec![HTTPS, 993, 8443]), forward, 0..3)
    }

    /// Returns the canonical declaration with no hostname served, then each of `apps` served by
    /// the component at its index, and each of `hosts` by the host at its index on its ports.
    fn served(
        apps: &[(Index, Hostname)],
        hosts: &[(Index, Hostname, BTreeMap<u16, Forward>)],
    ) -> Declaration {
        let mut declaration = declaration();
        for component in declaration.components.values_mut() {
            component.hostnames.clear();
        }
        for host in declaration.hosts.values_mut() {
            host.serve.clear();
        }
        let count = declaration.components.len();
        for (index, name) in apps {
            let mut components = declaration.components.values_mut();
            let component = components.nth(index.index(count)).expect("a component");
            component.hostnames.push(name.clone());
        }
        let count = declaration.hosts.len();
        for (index, name, ports) in hosts {
            let host = declaration
                .hosts
                .values_mut()
                .nth(index.index(count))
                .expect("a host");
            host.serve.insert(name.clone(), ports.clone());
        }
        declaration
    }

    /// Returns each route of `table`, by its port and hostname.
    fn routed(table: &Table) -> BTreeMap<(u16, Hostname), Route> {
        let mut routes = BTreeMap::new();
        for (&port, served) in &table.ports {
            match served {
                Port::Named(names) => routes.extend(
                    names
                        .iter()
                        .map(|(name, route)| ((port, name.clone()), route.clone())),
                ),
                Port::Raw(name, forwarded) => {
                    routes.insert((port, name.clone()), Route::Forward(forwarded.clone()));
                }
            }
        }
        routes
    }

    proptest! {
        // The hostnames of a declaration form a table exactly when none is served twice, and the
        // table then routes each hostname on each port that serves it, to its app or its host.
        // Port 80 and raw ports, the other conflicts, have tests of their own.
        #[test]
        fn a_table_exists_exactly_when_no_hostname_is_served_twice(
            apps in vec((any::<Index>(), pooled()), 0..4),
            hosts in vec((any::<Index>(), pooled(), ports()), 0..4),
        ) {
            let declaration = served(&apps, &hosts);
            let mut servers = BTreeMap::<&Hostname, usize>::new();
            let mut routes = BTreeMap::new();
            for (app, component) in &declaration.components {
                for name in &component.hostnames {
                    *servers.entry(name).or_default() += 1;
                    routes.insert((HTTPS, name.clone()), Route::App(app.clone()));
                }
            }
            for (host, declared) in &declaration.hosts {
                for (name, ports) in &declared.serve {
                    *servers.entry(name).or_default() += 1;
                    for (&port, &forward) in ports {
                        let forwarded = Forwarded { host: host.clone(), forward };
                        routes.insert((port, name.clone()), Route::Forward(forwarded));
                    }
                }
            }
            let table = Table::of(&declaration);
            let twice: Vec<&Hostname> = servers
                .into_iter()
                .filter(|&(_, count)| count > 1)
                .map(|(name, _)| name)
                .collect();
            if twice.is_empty() {
                prop_assert_eq!(table.map(|table| routed(&table)), Ok(routes));
            } else {
                prop_assert!(
                    matches!(&table, Err(Conflict::Twice(name)) if twice.contains(&name)),
                    "{twice:?} served twice, and the table is {table:?}",
                );
            }
        }
    }

    #[test]
    fn the_first_edge_orders_and_every_edge_and_the_server_hold_a_key() {
        let mut declaration = serving(&[(25, forward(25, Tls::Raw))]);
        assert_eq!(orderer(&declaration), Some(&CLOUD));
        assert_eq!(
            holders(&declaration, &MAIL),
            BTreeSet::from([&CLOUD, &GUEST])
        );
        assert_eq!(holders(&declaration, &HOSTNAME), BTreeSet::from([&CLOUD]));
        declaration.edges.clear();
        assert_eq!(orderer(&declaration), None);
    }

    #[test]
    fn the_proxy_exits_at_its_own_host_if_an_edge_and_else_at_the_first_edge() {
        let mut declaration = declaration();
        declaration.edges = vec![CLOUD, GUEST];
        assert_eq!(exit(&declaration, &GUEST), Some(&GUEST));
        assert_eq!(exit(&declaration, &LAPTOP), Some(&CLOUD));
        declaration.edges.clear();
        assert_eq!(exit(&declaration, &LAPTOP), None);
    }

    #[test]
    fn an_address_is_local_where_it_is_of_the_host_its_networks_or_no_one_host() {
        let table = [
            ("127.0.0.1", true),
            ("10.0.0.1", true),
            ("172.16.0.1", true),
            ("192.168.1.1", true),
            ("169.254.169.254", true),
            ("100.64.0.1", true),
            ("100.127.255.255", true),
            ("0.0.0.0", true),
            ("224.0.0.1", true),
            ("255.255.255.255", true),
            ("::1", true),
            ("::", true),
            ("fd00::1", true),
            ("fe80::1", true),
            ("ff02::1", true),
            ("::ffff:127.0.0.1", true),
            ("::ffff:10.0.0.1", true),
            ("::127.0.0.1", true),
            ("64:ff9b::7f00:1", true),
            ("64:ff9b:1::8c52:7006", true),
            ("192.0.0.1", true),
            ("192.0.0.255", true),
            ("240.0.0.1", true),
            ("100::1", true),
            ("100:0:0:1::1", true),
            ("2001::1", true),
            ("2001:1ff::1", true),
            ("5f00::1", true),
            ("192.0.0.9", false),
            ("192.0.0.10", false),
            ("2001:1::1", false),
            ("2001:1::2", false),
            ("2001:1::3", false),
            ("2001:3::1", false),
            ("2001:4:112::1", false),
            ("2001:20::1", false),
            ("2001:3f::1", false),
            ("2001:200::1", false),
            ("140.82.112.6", false),
            ("100.63.255.255", false),
            ("100.128.0.1", false),
            ("172.32.0.1", false),
            ("192.0.2.1", false),
            ("2606:50c0:8000::154", false),
            ("::ffff:140.82.112.6", false),
            ("64:ff9b::8c52:7006", false),
        ];
        for (text, expected) in table {
            let address: IpAddr = text.parse().expect("an address");
            assert_eq!(local(address), expected, "{text}");
        }
    }
}
