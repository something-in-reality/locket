//! What the proxy serves, computed from the declaration alone.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::declaration::{Declaration, Forward, Tls};
use crate::{Hostname, Name, Path};

pub const PROXY: Name = Name::from_static("proxy");

/// The port of the proxy's redirect to HTTPS.
pub const HTTP: u16 = 80;

pub const HTTPS: u16 = 443;

/// The public ports of the proxy, each with what it serves.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Table {
    pub ports: BTreeMap<u16, Port>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Port {
    /// Each connection goes to the hostname that its ClientHello names.
    Named(BTreeMap<Hostname, Route>),
    /// One hostname, whose connections the proxy forwards without reading them.
    Raw(Hostname, Forwarded),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// The proxy ends TLS, and sends each request to the app through `wasi:http/handler`.
    App,
    Forward(Forwarded),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forwarded {
    pub host: Name,
    pub forward: Forward,
}

/// Why the hostnames of a declaration do not form a [`Table`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Conflict {
    #[error("`{0}` is served twice")]
    Twice(Hostname),
    #[error("`{0}` is served on port 80, which is the proxy's redirect to HTTPS")]
    Redirect(Hostname),
    #[error("port {port} serves `{name}` raw, and another hostname")]
    Shared { port: u16, name: Hostname },
}

impl Table {
    pub fn of(declaration: &Declaration) -> Result<Table, Conflict> {
        let mut served = BTreeSet::new();
        let mut once = |name: &Hostname| {
            served
                .insert(name.clone())
                .then_some(())
                .ok_or_else(|| Conflict::Twice(name.clone()))
        };
        let mut entries = Vec::new();
        for component in declaration.components.values() {
            for name in &component.hostnames {
                once(name)?;
                entries.push((HTTPS, name.clone(), Route::App));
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

/// Returns who reads the key of the certificate of `name` that the proxy made: [`PROXY`] of another host
/// whose modules serve the name.
#[must_use]
pub fn readers(declaration: &Declaration, name: &Hostname) -> BTreeSet<Path> {
    let hosts = declaration.hosts.iter();
    let hosts = hosts.filter(|(host, declared)| {
        declaration.proxy.as_ref() != Some(host) && declared.serve.contains_key(name)
    });
    let readers = hosts.map(|(host, _)| Path {
        host: host.clone(),
        component: Some(PROXY),
    });
    readers.collect()
}

/// Returns whether `address` is of the host itself, of its networks, or of no single host, so that
/// a request to it does not reach the internet.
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

/// The IPv4 networks that are [`local`]: those of IANA's special-purpose registry that are not
/// globally reachable, but for documentation and benchmarks, and multicast.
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

/// The networks within [`LOCAL_V4`] that the registry lists as globally reachable.
pub const GLOBAL_V4: [(Ipv4Addr, u32); 2] = [
    (Ipv4Addr::new(192, 0, 0, 9), 32),
    (Ipv4Addr::new(192, 0, 0, 10), 32),
];

/// The IPv6 networks that are [`local`]: those of IANA's special-purpose registry that are not
/// globally reachable, but for documentation, and multicast.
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

/// The networks within [`LOCAL_V6`] that the registry lists as globally reachable.
pub const GLOBAL_V6: [(Ipv6Addr, u32); 7] = [
    (Ipv6Addr::new(0x2001, 1, 0, 0, 0, 0, 0, 1), 128),
    (Ipv6Addr::new(0x2001, 1, 0, 0, 0, 0, 0, 2), 128),
    (Ipv6Addr::new(0x2001, 1, 0, 0, 0, 0, 0, 3), 128),
    (Ipv6Addr::new(0x2001, 3, 0, 0, 0, 0, 0, 0), 32),
    (Ipv6Addr::new(0x2001, 4, 0x112, 0, 0, 0, 0, 0), 48),
    (Ipv6Addr::new(0x2001, 0x20, 0, 0, 0, 0, 0, 0), 28),
    (Ipv6Addr::new(0x2001, 0x30, 0, 0, 0, 0, 0, 0), 28),
];

fn local_v4(address: Ipv4Addr) -> bool {
    let within = |&(network, length): &(Ipv4Addr, u32)| {
        let mask = u32::MAX.checked_shl(32 - length).unwrap_or(0);
        (address.to_bits() & mask) == network.to_bits()
    };
    LOCAL_V4.iter().any(within) && !GLOBAL_V4.iter().any(within)
}

/// Returns the IPv4 address in `address`: IPv4-mapped, IPv4-compatible, or in NAT64's well-known
/// prefix.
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
    use crate::test::{HOSTNAME, LAPTOP, VM};

    const MAIL: Hostname = Hostname::from_static("mail.example.org");

    fn forward(port: u16, tls: Tls) -> Forward {
        Forward {
            port,
            tls,
            proxy: true,
        }
    }

    fn serving(ports: &[(u16, Forward)]) -> Declaration {
        let mut declaration = Declaration::default();
        let vm = declaration.hosts.get_mut(&VM).expect("the vm");
        vm.serve.insert(MAIL, ports.iter().copied().collect());
        declaration
    }

    #[test]
    fn an_apps_hostname_is_served_on_443_by_the_app() {
        let table = Table::of(&Declaration::default()).expect("a table");
        let named = BTreeMap::from([(HOSTNAME, Route::App)]);
        assert_eq!(table.ports, BTreeMap::from([(HTTPS, Port::Named(named))]));
    }

    #[test]
    fn a_modules_port_is_forwarded_to_its_host_beside_the_apps() {
        let imap = forward(1993, Tls::Terminate);
        let smtp = forward(25, Tls::Raw);
        let relay = forward(7843, Tls::Passthrough);
        let table = Table::of(&serving(&[(993, imap), (25, smtp), (443, relay)]));
        let to = |forward| Forwarded { host: VM, forward };
        let named = |routes: &[(Hostname, Route)]| Port::Named(routes.iter().cloned().collect());
        let expected = BTreeMap::from([
            (25, Port::Raw(MAIL, to(smtp))),
            (
                443,
                named(&[(HOSTNAME, Route::App), (MAIL, Route::Forward(to(relay)))]),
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
        let vm = declaration.hosts.get_mut(&VM).expect("the vm");
        vm.serve.insert(HOSTNAME, BTreeMap::new());
        assert_eq!(Table::of(&declaration), Err(Conflict::Twice(HOSTNAME)));
    }

    #[test]
    fn port_80_is_the_proxys_redirect() {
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

    fn pooled() -> impl Strategy<Value = Hostname> {
        select(vec![
            HOSTNAME,
            MAIL,
            Hostname::from_static("other.example.org"),
        ])
    }

    fn ports() -> impl Strategy<Value = BTreeMap<u16, Forward>> {
        let tls = select(vec![Tls::Terminate, Tls::Passthrough]);
        let forward = (any::<u16>(), tls, any::<bool>()).prop_map(|(port, tls, proxy)| Forward {
            port,
            tls,
            proxy,
        });
        btree_map(select(vec![HTTPS, 993, 8443]), forward, 0..3)
    }

    fn served(
        apps: &[(Index, Hostname)],
        hosts: &[(Index, Hostname, BTreeMap<u16, Forward>)],
    ) -> Declaration {
        let mut declaration = Declaration::default();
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
            for component in declaration.components.values() {
                for name in &component.hostnames {
                    *servers.entry(name).or_default() += 1;
                    routes.insert((HTTPS, name.clone()), Route::App);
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
    fn a_host_other_than_the_proxy_reads_the_keys_of_the_names_that_it_serves() {
        let mut declaration = serving(&[(25, forward(25, Tls::Raw))]);
        let read = |declaration: &Declaration, name: &Hostname| {
            let readers = readers(declaration, name).into_iter();
            readers.map(|reader| reader.to_string()).collect::<Vec<_>>()
        };
        assert_eq!(read(&declaration, &MAIL), ["vm/proxy"]);
        assert_eq!(read(&declaration, &HOSTNAME), Vec::<String>::new());
        declaration.proxy = Some(VM);
        assert_eq!(read(&declaration, &MAIL), Vec::<String>::new());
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
