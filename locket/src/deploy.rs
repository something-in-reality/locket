//! `locket:deploy@1`: the locket's files as a signed declaration. `deploy` handles it.
//!
//! The `locket` command sends these in order:
//!
//! 1. [`Evaluate`]: the declaration with each host's system and each built component's source
//!    unset, the derivations of those, the machines to make, and what the hosts require.
//! 2. [`Build`]: copies the derivations to the cache and publishes them, for `nix` to realise.
//! 3. [`Sign`]: given what `locket:run` holds built, the declaration naming what exists, signed.
//! 4. [`Publish`]: the signed declaration, on its topic.
//!
//! Between them it plans and applies each provider's resources ([`provider`](crate::provider)),
//! which [`resources`] derives.

use std::collections::BTreeMap;
use std::net::IpAddr;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::bucket::Bucket;
use crate::declaration::{Declaration, Signed};
use crate::dns::{Kind, Record};
use crate::machine::Machine;
use crate::nix::Derivation;
use crate::provider::Resource as _;
use crate::{Error, Package, Request, Result};

/// The operations of `locket:deploy@1`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema, derive_more::From)]
pub enum Deploy {
    /// Evaluates the files.
    Evaluate(Evaluate),
    /// Publishes derivations to build.
    Build(Build),
    /// Signs the declaration.
    Sign(Sign),
    /// Publishes the signed declaration.
    Publish(Publish),
}

impl Package for Deploy {
    const NAME: &'static str = "locket:deploy@1";
}

/// Evaluates the locket's files. Gets [`Evaluated`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Evaluate;

impl Request for Evaluate {
    type Response = Evaluated;
    type Package = Deploy;
}

/// What the locket's files evaluate to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Evaluated {
    /// The declaration, with each host's system and each built component's source unset.
    pub declaration: Declaration,
    /// The derivation of each host's system, by host.
    pub systems: BTreeMap<String, Derivation>,
    /// The derivation of each built component's source, by component.
    pub sources: BTreeMap<String, Derivation>,
    /// The machines stated, by the component that provides each.
    pub machines: BTreeMap<String, Vec<Machine>>,
    /// What each host's modules require of the accounts, by host.
    pub requirements: BTreeMap<String, Requirements>,
}

/// Copies each derivation's closure to the cache and publishes it on `locket:derivation`. Gets
/// `()`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Build(pub Vec<Derivation>);

impl Request for Build {
    type Response = ();
    type Package = Deploy;
}

/// Sets each system and source that `locket:run` holds built, sets the serial, and signs the
/// declaration. Gets [`Signed`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Sign {
    /// The declaration an [`Evaluate`] returned.
    pub declaration: Declaration,
    /// The derivation of each host's system, by host, as the [`Evaluate`] returned them.
    pub systems: BTreeMap<String, Derivation>,
    /// The derivation of each built component's source, by component, as the [`Evaluate`]
    /// returned them.
    pub sources: BTreeMap<String, Derivation>,
}

impl Request for Sign {
    type Response = Signed;
    type Package = Deploy;
}

/// Publishes the signed declaration. Gets its offset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Publish(pub Signed);

impl Request for Publish {
    type Response = u64;
    type Package = Deploy;
}

/// What a host's modules require of the accounts, beside its machine.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Requirements {
    /// The DNS names that resolve to the host's addresses.
    pub names: Vec<String>,
    /// The DNS records it needs beside those.
    pub records: Vec<Record>,
    /// The buckets it writes, by the component that provides each.
    pub buckets: BTreeMap<String, Vec<Bucket>>,
}

/// What a declaration needs of the accounts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resources {
    /// The DNS records.
    pub records: Vec<Record>,
    /// The buckets, by the component that provides each.
    pub buckets: BTreeMap<String, Vec<Bucket>>,
}

/// Returns what `declaration` needs of the accounts.
///
/// The records are an address record of each component's name on each address of each host of
/// the [`edge`](Declaration::edge), of each host's own names on its addresses, and each record
/// the hosts' `requirements` state. A host whose machine is not among `machines` has no address.
///
/// # Errors
///
/// Returns [`Error::Reject`] where an address a machine was assigned is not an IP address, or a
/// bucket's provider handles no buckets.
pub fn resources(
    declaration: &Declaration,
    requirements: &BTreeMap<String, Requirements>,
    machines: &[Machine],
) -> Result<Resources> {
    let addresses = |host: &str| -> Result<Vec<(Kind, String)>> {
        let machine = machines.iter().filter(|machine| machine.host == host);
        machine
            .flat_map(|machine| &machine.addresses)
            .map(|address| match address.parse::<IpAddr>() {
                Ok(IpAddr::V4(_)) => Ok((Kind::A, address.clone())),
                Ok(IpAddr::V6(_)) => Ok((Kind::Aaaa, address.clone())),
                Err(_) => Err(Error::Reject(format!("invalid address `{address}` of `{host}`"))),
            })
            .collect()
    };
    let edge = declaration.edge();
    let mut served: Vec<(&str, &str)> = Vec::new();
    for component in declaration.components.values() {
        for name in &component.names {
            served.extend(edge.iter().map(|&host| (name.as_str(), host)));
        }
    }
    for (host, required) in requirements {
        served.extend(required.names.iter().map(|name| (name.as_str(), host.as_str())));
    }
    let mut records = Vec::new();
    for (name, host) in served {
        for (kind, value) in addresses(host)? {
            records.push(Record { name: name.into(), kind, value });
        }
    }
    records.extend(requirements.values().flat_map(|required| required.records.iter().cloned()));
    records.sort();
    records.dedup();

    let handlers = declaration.handlers(Bucket::PACKAGE);
    let mut buckets: BTreeMap<String, Vec<Bucket>> = BTreeMap::new();
    for required in requirements.values() {
        for (provider, stated) in &required.buckets {
            if !handlers.contains(&provider.as_str()) {
                return Err(Error::Reject(format!(
                    "`{provider}` provides buckets, and does not handle `{}`",
                    Bucket::PACKAGE
                )));
            }
            buckets.entry(provider.clone()).or_default().extend(stated.iter().cloned());
        }
    }
    Ok(Resources { records, buckets })
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;
    use crate::declaration::{Component, Grants, Line, Platform, Source, Wasi, World};
    use crate::machine::Ports;
    use crate::{Blob, Hash, Interface};

    fn component(hosts: &[&str], world: World, names: &[&str]) -> Component {
        Component {
            source: Source::Blob(Blob {
                hash: Hash([0; 32]),
                size: 0,
                media_type: "application/wasm".into(),
            }),
            world,
            hosts: hosts.iter().map(|&host| host.into()).collect(),
            names: names.iter().map(|&name| name.into()).collect(),
            access: Vec::new(),
            settings: BTreeMap::new(),
            grants: Grants::default(),
            memory: 1 << 20,
        }
    }

    fn declaration() -> Declaration {
        let edge = World { wasi: [Wasi::HttpHandlerImport].into(), ..World::default() };
        let handles = |packages: &[&str]| World {
            lines: packages
                .iter()
                .map(|&package| Line { package: package.into(), interface: Interface::Handler })
                .collect(),
            ..World::default()
        };
        let components = [
            ("reverse-proxy", component(&["exeter"], edge, &[])),
            ("site", component(&["vm"], World::default(), &["example.org"])),
            ("cloudflare", component(&["exeter"], handles(&["locket:dns@1", "locket:bucket@1"]), &[])),
        ];
        Declaration {
            locket: "home".into(),
            serial: 1,
            hosts: BTreeMap::new(),
            components: components.into_iter().map(|(name, c)| (name.into(), c)).collect(),
            issuer: None,
        }
    }

    fn machine(host: &str, addresses: &[&str]) -> Machine {
        Machine {
            host: host.into(),
            platform: Platform::Aarch64Linux,
            settings: BTreeMap::new(),
            image: "nixos.raw".into(),
            credential: Vec::new(),
            addresses: addresses.iter().map(|&address| address.into()).collect(),
            ports: Ports::default(),
        }
    }

    fn record(name: &str, kind: Kind, value: &str) -> Record {
        Record { name: name.into(), kind, value: value.into() }
    }

    #[test]
    fn names_resolve_to_the_edge_and_hosts_to_themselves() {
        let bucket = Bucket { name: "backup".into(), settings: BTreeMap::new() };
        let required = Requirements {
            names: vec!["vm.example.org".into()],
            records: vec![record("example.org", Kind::Mx, "10 mail.example.org")],
            buckets: [("cloudflare".to_owned(), vec![bucket])].into(),
        };
        let requirements = [("vm".to_owned(), required)].into();
        let machines =
            [machine("exeter", &["192.0.2.1", "2001:db8::1"]), machine("vm", &["192.0.2.2"])];
        let Resources { records, buckets } =
            resources(&declaration(), &requirements, &machines).expect("resources");
        assert_eq!(
            records,
            [
                record("example.org", Kind::A, "192.0.2.1"),
                record("example.org", Kind::Aaaa, "2001:db8::1"),
                record("example.org", Kind::Mx, "10 mail.example.org"),
                record("vm.example.org", Kind::A, "192.0.2.2"),
            ]
        );
        assert_eq!(buckets["cloudflare"][0].name, "backup");
    }

    #[test]
    fn foreign_buckets_and_addresses_that_are_no_ip_are_refused() {
        let bucket = Bucket { name: "b".into(), settings: BTreeMap::new() };
        let required = Requirements {
            buckets: [("site".to_owned(), vec![bucket])].into(),
            ..Requirements::default()
        };
        let requirements = [("exeter".to_owned(), required)].into();
        let refused = resources(&declaration(), &requirements, &[]).expect_err("no handler");
        assert_eq!(
            refused,
            Error::Reject("`site` provides buckets, and does not handle `locket:bucket@1`".into())
        );
        let machines = [machine("exeter", &["exeter.internal"])];
        let refused = resources(&declaration(), &BTreeMap::new(), &machines).expect_err("no IP");
        assert_eq!(refused, Error::Reject("invalid address `exeter.internal` of `exeter`".into()));
    }

    #[test]
    fn schemas() {
        expect![[r#"
            Deploy 444506126489ac42
            Evaluate ae7e02864c3264af
            Evaluated a3070eed8f8a96ca
            Build 9ca9e7a6cef0cfd3
            Sign 40ca3507687fd869
            Publish 8fd021b5b77504b6
            Requirements c8377626f3e14b27
        "#]].assert_eq(&schemas!(
            Deploy, Evaluate, Evaluated, Build, Sign, Publish, Requirements,
        ));
    }
}
