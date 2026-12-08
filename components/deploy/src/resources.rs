//! What a declaration needs of the accounts, given its hosts' requirements and its machines as
//! made: the DNS records and the buckets, each under the component that provides it.

use std::collections::BTreeMap;
use std::net::IpAddr;

use locket::bucket::Bucket;
use locket::declaration::{Declaration, Hosts};
use locket::deploy::Requirements;
use locket::dns::{Kind, Record};
use locket::machine::Machine;
use locket::provider::Resource;

/// The component that serves every component's names: their addresses are its hosts'.
pub(crate) const EDGE: &str = "reverse-proxy";

/// The records and the buckets stated, each by the component that provides it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Resources {
    /// The DNS records, by provider.
    pub(crate) records: BTreeMap<String, Vec<Record>>,
    /// The buckets, by provider.
    pub(crate) buckets: BTreeMap<String, Vec<Bucket>>,
}

/// Returns what `declaration` needs of the accounts: an address record of each name on each
/// address of the host that serves it, each record the hosts' `requirements` state, and each
/// bucket.
///
/// A component's names are served by the hosts of [`EDGE`], and a host's own by the host. A host
/// whose machine is not among `machines` has no address. The records are provided by the one
/// component that handles `locket:dns@1`.
///
/// # Errors
///
/// Returns why: an address a machine was assigned is not an IP address, the records have no one
/// provider, or a bucket's provider handles no buckets.
pub(crate) fn resources(
    declaration: &Declaration,
    requirements: &BTreeMap<String, Requirements>,
    machines: &[Machine],
) -> Result<Resources, String> {
    let addresses = |host: &str| -> Result<Vec<(Kind, String)>, String> {
        let machine = machines.iter().filter(|machine| machine.host == host);
        machine
            .flat_map(|machine| &machine.addresses)
            .map(|address| match address.parse::<IpAddr>() {
                Ok(IpAddr::V4(_)) => Ok((Kind::A, address.clone())),
                Ok(IpAddr::V6(_)) => Ok((Kind::Aaaa, address.clone())),
                Err(_) => Err(format!("invalid address `{address}` of `{host}`")),
            })
            .collect()
    };
    let edge = match declaration.components.get(EDGE).map(|edge| &edge.hosts) {
        Some(Hosts::Named(hosts)) => hosts.as_slice(),
        Some(Hosts::Operator) | None => &[],
    };
    let mut served: Vec<(&str, &str)> = Vec::new();
    for component in declaration.components.values() {
        for name in &component.names {
            served.extend(edge.iter().map(|host| (name.as_str(), host.as_str())));
        }
    }
    for (host, required) in requirements {
        served.extend(
            required
                .names
                .iter()
                .map(|name| (name.as_str(), host.as_str())),
        );
    }
    let mut records = Vec::new();
    for (name, host) in served {
        for (kind, value) in addresses(host)? {
            records.push(Record {
                name: name.into(),
                kind,
                value,
            });
        }
    }
    records.extend(
        requirements
            .values()
            .flat_map(|required| required.records.iter().cloned()),
    );
    records.sort();
    records.dedup();

    let mut resources = Resources::default();
    if !records.is_empty() {
        let provider = declaration.handler(Record::PACKAGE).ok_or_else(|| {
            format!(
                "no one component handles `{}`, which the records need",
                Record::PACKAGE
            )
        })?;
        resources.records.insert(provider.into(), records);
    }
    let handlers = declaration.handlers(Bucket::PACKAGE);
    for required in requirements.values() {
        for (provider, buckets) in &required.buckets {
            if !handlers.contains(&provider.as_str()) {
                return Err(format!(
                    "`{provider}` provides buckets, and does not handle `{}`",
                    Bucket::PACKAGE
                ));
            }
            resources
                .buckets
                .entry(provider.clone())
                .or_default()
                .extend(buckets.iter().cloned());
        }
    }
    Ok(resources)
}

#[cfg(test)]
mod tests {
    use locket::Interface;
    use locket::declaration::{Component, Grants, Line, Platform, Source};
    use locket::machine::Ports;
    use locket::{Blob, Hash};

    use super::*;

    fn blob() -> Blob {
        Blob {
            hash: Hash([0; 32]),
            size: 0,
            media_type: "application/wasm".into(),
        }
    }

    fn component(hosts: &[&str], world: &[(&str, Interface)], names: &[&str]) -> Component {
        Component {
            source: Source::Blob(blob()),
            world: world
                .iter()
                .map(|&(package, interface)| Line {
                    package: package.into(),
                    interface,
                })
                .collect(),
            hosts: Hosts::Named(hosts.iter().map(|&host| host.into()).collect()),
            names: names.iter().map(|&name| name.into()).collect(),
            access: Vec::new(),
            settings: BTreeMap::new(),
            grants: Grants::default(),
            memory: 1 << 20,
        }
    }

    fn declaration() -> Declaration {
        let components = [
            ("reverse-proxy", component(&["exeter"], &[], &[])),
            ("site", component(&["vm"], &[], &["example.org"])),
            (
                "cloudflare",
                component(
                    &["exeter"],
                    &[
                        ("locket:dns@1", Interface::Handler),
                        ("locket:bucket@1", Interface::Handler),
                    ],
                    &[],
                ),
            ),
        ];
        Declaration {
            locket: "home".into(),
            hosts: BTreeMap::new(),
            components: components
                .into_iter()
                .map(|(name, component)| (name.into(), component))
                .collect(),
            issuers: Vec::new(),
        }
    }

    fn machine(host: &str, addresses: &[&str]) -> Machine {
        Machine {
            host: host.into(),
            platform: Platform::Aarch64Linux,
            settings: BTreeMap::new(),
            image: blob(),
            credential: Vec::new(),
            addresses: addresses.iter().map(|&address| address.into()).collect(),
            ports: Ports::default(),
        }
    }

    fn record(name: &str, kind: Kind, value: &str) -> Record {
        Record {
            name: name.into(),
            kind,
            value: value.into(),
        }
    }

    #[test]
    fn names_resolve_to_the_edge_and_hosts_to_themselves() {
        let mut requirements = BTreeMap::new();
        requirements.insert(
            "vm".to_owned(),
            Requirements {
                names: vec!["vm.example.org".into()],
                records: vec![record("example.org", Kind::Mx, "10 mail.example.org")],
                buckets: [(
                    "cloudflare".to_owned(),
                    vec![Bucket {
                        name: "backup".into(),
                        settings: BTreeMap::new(),
                    }],
                )]
                .into(),
            },
        );
        let machines = [
            machine("exeter", &["192.0.2.1", "2001:db8::1"]),
            machine("vm", &["192.0.2.2"]),
        ];
        let resources = resources(&declaration(), &requirements, &machines).expect("resources");
        assert_eq!(
            resources.records["cloudflare"],
            [
                record("example.org", Kind::A, "192.0.2.1"),
                record("example.org", Kind::Aaaa, "2001:db8::1"),
                record("example.org", Kind::Mx, "10 mail.example.org"),
                record("vm.example.org", Kind::A, "192.0.2.2"),
            ]
        );
        assert_eq!(resources.buckets["cloudflare"][0].name, "backup");
    }

    #[test]
    fn records_without_a_provider_and_foreign_buckets_are_refused() {
        let mut declaration = declaration();
        declaration.components.remove("cloudflare");
        let machines = [machine("exeter", &["192.0.2.1"])];
        let refused =
            resources(&declaration, &BTreeMap::new(), &machines).expect_err("no provider");
        assert_eq!(
            refused,
            "no one component handles `locket:dns@1`, which the records need"
        );

        let required = Requirements {
            buckets: [(
                "site".to_owned(),
                vec![Bucket {
                    name: "b".into(),
                    settings: BTreeMap::new(),
                }],
            )]
            .into(),
            ..Requirements::default()
        };
        let requirements = [("exeter".to_owned(), required)].into();
        let refused = resources(&declaration, &requirements, &[]).expect_err("no bucket handler");
        assert_eq!(
            refused,
            "`site` provides buckets, and does not handle `locket:bucket@1`"
        );
    }

    #[test]
    fn address_that_is_no_ip_is_refused() {
        let machines = [machine("exeter", &["exeter.internal"])];
        let refused = resources(&declaration(), &BTreeMap::new(), &machines).expect_err("no IP");
        assert_eq!(refused, "invalid address `exeter.internal` of `exeter`");
    }
}
