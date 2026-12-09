//! The address records of the locket's names: each name points at each host of the components
//! that import `wasi:http/handler` ([`Declaration::edge`]), by an `A` record to each of the
//! host's public IPv4 addresses and an `AAAA` record to each public IPv6 one.
//!
//! A host's addresses are those its machine's provider lists. A host this deploy makes has none
//! yet: its name is [`Pending`], and its records are derived again once it is made.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use schema::declaration::Declaration;
use schema::provider::{Kind, Record};

use crate::Refusal;

/// A name that points at a host this deploy makes, whose address is known once it is made.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pending {
    /// The name.
    pub name: String,
    /// The host.
    pub host: String,
}

/// The address records of the names, and the names that wait for a host to be made.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Addressed {
    /// Each record, in order.
    pub records: Vec<Record>,
    /// Each name that points at a host `made` holds.
    pub pending: Vec<Pending>,
}

/// Returns the address records of each name of `declaration`, from the addresses of each host
/// `addresses` holds; a host `made` holds is pending.
///
/// # Errors
///
/// Returns [`Refusal::Unaddressed`] for a name none of whose hosts has a public address or is
/// made.
pub fn addressed(
    declaration: &Declaration,
    addresses: &BTreeMap<String, Vec<String>>,
    made: &BTreeSet<String>,
) -> Result<Addressed, Refusal> {
    let names: BTreeSet<&str> = declaration
        .components
        .values()
        .flat_map(|component| component.names.iter().map(String::as_str))
        .collect();
    let edge = declaration.edge();
    let mut addressed = Addressed::default();
    for name in names {
        let mut pointed = false;
        for &host in &edge {
            if made.contains(host) {
                addressed.pending.push(Pending {
                    name: name.to_owned(),
                    host: host.to_owned(),
                });
                pointed = true;
                continue;
            }
            let held = addresses.get(host).into_iter().flatten();
            for (kind, address) in held.filter_map(|address| Some((public(address)?, address))) {
                addressed.records.push(Record {
                    name: name.to_owned(),
                    kind,
                    value: address.clone(),
                });
                pointed = true;
            }
        }
        if !pointed {
            return Err(Refusal::Unaddressed(name.to_owned()));
        }
    }
    Ok(addressed)
}

/// Returns the type of the record of `address` where it is a public address: `A` for IPv4,
/// `AAAA` for IPv6; `None` for a private, loopback, link-local or unspecified one, or text that is
/// no address.
fn public(address: &str) -> Option<Kind> {
    match address.parse::<IpAddr>().ok()? {
        IpAddr::V4(v4) => {
            let private = v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast();
            (!private).then_some(Kind::A)
        }
        IpAddr::V6(v6) => {
            let private = v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_unique_local()
                || v6.is_unicast_link_local();
            (!private).then_some(Kind::Aaaa)
        }
    }
}

#[cfg(test)]
mod tests {
    use schema::Hash;
    use schema::blob::Object;
    use schema::declaration::{Component, Grants, Host, Platform, Source, World};
    use schema::interface::HTTP_HANDLER;

    use super::*;

    fn component(hosts: &[&str], imports: &[&str], names: &[&str]) -> Component {
        let owned = |items: &[&str]| items.iter().map(|&item| item.to_owned()).collect();
        Component {
            source: Source::Blob(Object {
                hash: Hash([1; 32]),
                size: 1,
            }),
            world: World {
                imports: owned(imports),
                exports: Vec::new(),
            },
            hosts: hosts
                .iter()
                .map(|host| host.parse().expect("a name"))
                .collect(),
            names: owned(names),
            settings: BTreeMap::new(),
            grants: Grants::default(),
            memory: 1 << 20,
        }
    }

    /// `site` serves two names; `reverse-proxy` imports `wasi:http/handler` on `edge` and `west`.
    fn declaration() -> Declaration {
        let host = || Host {
            id: iroh_base::SecretKey::from_bytes(&[1; 32])
                .public()
                .to_string()
                .parse()
                .expect("an endpoint id is a host's id"),
            platform: Platform::X86_64Linux,
            system: None,
            machine: None,
        };
        Declaration {
            locket: schema::Name::from_static("home"),
            serial: 1,
            hosts: ["edge", "west", "store"]
                .map(|name| (schema::Name::from_static(name), host()))
                .into(),
            stores: vec![schema::Name::from_static("store")],
            components: BTreeMap::from([
                (
                    schema::Name::from_static("reverse-proxy"),
                    component(&["edge", "west"], &[HTTP_HANDLER], &[]),
                ),
                (
                    schema::Name::from_static("site"),
                    component(&["store"], &[], &["example.org", "www.example.org"]),
                ),
            ]),
            topics: BTreeMap::new(),
        }
    }

    fn record(name: &str, kind: Kind, value: &str) -> Record {
        Record {
            name: name.into(),
            kind,
            value: value.into(),
        }
    }

    fn addresses(held: &[(&str, &[&str])]) -> BTreeMap<String, Vec<String>> {
        held.iter()
            .map(|&(host, addresses)| {
                (
                    host.to_owned(),
                    addresses.iter().map(|&a| a.to_owned()).collect(),
                )
            })
            .collect()
    }

    // Each name points at each public address of each host at the edge: IPv4 by `A`, IPv6 by
    // `AAAA`; a private address points nothing at it.
    #[test]
    fn each_name_points_at_each_public_address_of_each_edge_host() {
        let held = addresses(&[
            ("edge", &["203.0.113.7", "2001:db8::7", "10.128.0.2"]),
            ("west", &["fd00::1", "198.51.100.9"]),
            ("store", &["192.0.2.1"]),
        ]);
        let addressed = addressed(&declaration(), &held, &BTreeSet::new()).expect("addressed");
        assert_eq!(
            addressed.records,
            [
                record("example.org", Kind::A, "203.0.113.7"),
                record("example.org", Kind::Aaaa, "2001:db8::7"),
                record("example.org", Kind::A, "198.51.100.9"),
                record("www.example.org", Kind::A, "203.0.113.7"),
                record("www.example.org", Kind::Aaaa, "2001:db8::7"),
                record("www.example.org", Kind::A, "198.51.100.9"),
            ]
        );
        assert_eq!(addressed.pending, []);
    }

    // A host this deploy makes is pending for each name, and its records wait for its address.
    #[test]
    fn a_host_this_deploy_makes_is_pending() {
        let held = addresses(&[("west", &["198.51.100.9"])]);
        let made = BTreeSet::from(["edge".to_owned()]);
        let addressed = addressed(&declaration(), &held, &made).expect("addressed");
        let pending = |name: &str| Pending {
            name: name.into(),
            host: "edge".into(),
        };
        assert_eq!(
            addressed.pending,
            [pending("example.org"), pending("www.example.org")]
        );
        assert_eq!(addressed.records.len(), 2);
    }

    // A name none of whose hosts has a public address, or is made, is refused.
    #[test]
    fn a_name_with_no_public_address_is_refused() {
        let held = addresses(&[("edge", &["10.128.0.2"])]);
        let refused = addressed(&declaration(), &held, &BTreeSet::new());
        assert!(
            matches!(&refused, Err(Refusal::Unaddressed(name)) if name == "example.org"),
            "{refused:?}"
        );
        let mut unnamed = declaration();
        unnamed
            .components
            .get_mut("site")
            .expect("site")
            .names
            .clear();
        assert_eq!(
            addressed(&unnamed, &BTreeMap::new(), &BTreeSet::new()).expect("nothing to address"),
            Addressed::default()
        );
    }
}
