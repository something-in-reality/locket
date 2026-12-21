//! The DNS records of the locket's hostnames, and the zone each record belongs to.
//!
//! Each hostname the locket serves, either an app's or one that a module serves on its ports,
//! points at each edge, with an `A` record for each of the edge's observed public IPv4 addresses
//! and an `AAAA` record for each observed public IPv6 address. A host whose addresses are
//! awaited, such as one this deploy creates, has no addresses yet. Its hostnames are
//! [`Pending`], and their records are derived again once its addresses are observed. Each record
//! that a module declares is published alongside them. A record belongs to the zone whose name is
//! the longest suffix of the record's name; a zone is an account of a vendor whose provider
//! publishes records.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use schema::interface::infrastructure::DNS;
use schema::provider::dns::{Kind, Record};
use schema::{Hostname, Name};

use crate::{Account, Error, Manifest, Role, accounts, declare};

/// A name that points at a host whose addresses are awaited.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pending {
    /// The name.
    pub name: Hostname,
    /// The host.
    pub host: Name,
    /// The vendor whose zone contains the name. It publishes the name's records once the host's
    /// addresses are observed.
    pub vendor: Name,
    /// The zone, which is the vendor's account that contains the name.
    pub account: String,
}

/// The records of the locket's hostnames, keyed by the zone that contains each, and the hostnames
/// that are waiting for a host's addresses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Addressed {
    /// Each record, keyed by its zone, an account of the vendor that publishes it, in order.
    /// Every zone of a vendor that publishes names is present, with no records if it contains
    /// none.
    pub records: BTreeMap<Account, Vec<Record>>,
    /// Each name that points at a host in `awaited`.
    pub pending: Vec<Pending>,
}

impl Manifest<'_> {
    /// Returns the records of the hostnames of the locket `locket` of `files`, with its hosts as
    /// `printed` contains them. Each hostname that an app or a module serves points at each
    /// edge's addresses in `addresses`, which forward it, except the relay's: it points at the
    /// host that serves it, the first edge that runs NixOS, which alone answers QUIC address
    /// discovery on UDP. A record for an edge in `awaited`, whose addresses are not yet observed,
    /// is pending. `release` contains the settings of each component of locket's release; their
    /// worlds name the vendors that publish records.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unaddressed`] for a name with no edge that has a public address or is
    /// awaited, and [`Error::Unzoned`] for a record, or a pending name, that no zone contains.
    pub fn records(
        &self,
        addresses: &BTreeMap<Name, Vec<IpAddr>>,
        awaited: &BTreeSet<Name>,
    ) -> Result<Addressed, Error> {
        let Manifest {
            locket,
            release,
            printed,
            ..
        } = *self;
        let evaluations = declare::evaluations(locket, printed);
        let names = declare::served(locket, &evaluations);
        let accounts = accounts(locket);
        let zones: Vec<&Account> = (accounts.iter())
            .filter(|account| {
                (release.get(&account.vendor)).is_some_and(|defined| defined.world.exports(&DNS))
            })
            .collect();
        // The zone that is the longest suffix of `name`.
        let zone = |name: &Hostname| -> Result<&Account, Error> {
            let longest = (zones.iter())
                .filter(|zone| {
                    name == zone.name.as_str() || name.ends_with(&format!(".{}", zone.name))
                })
                .max_by_key(|zone| zone.name.len());
            longest.copied().ok_or_else(|| Error::Unzoned(name.clone()))
        };
        let edges: Vec<&Name> = locket.with(Role::Edge).collect();
        let relayer = declare::relayer(locket, &evaluations);
        let mut listed = Vec::new();
        let mut pending = Vec::new();
        for name in names {
            let hosts = match relayer {
                Some(relayer) if locket.relay.as_ref() == Some(name) => vec![relayer],
                _ => edges.clone(),
            };
            let mut pointed = false;
            for &host in &hosts {
                if awaited.contains(host) {
                    let zone = zone(name)?;
                    pending.push(Pending {
                        name: name.clone(),
                        host: host.clone(),
                        vendor: zone.vendor.clone(),
                        account: zone.name.clone(),
                    });
                    pointed = true;
                    continue;
                }
                let known = addresses.get(host).into_iter().flatten();
                for (kind, address) in known.filter_map(|&address| Some((kind(address)?, address)))
                {
                    let record = Record {
                        name: name.to_string(),
                        kind,
                        value: address.to_string(),
                    };
                    listed.push((name, record));
                    pointed = true;
                }
            }
            if !pointed {
                return Err(Error::Unaddressed(name.clone()));
            }
        }
        listed.extend(
            evaluations
                .values()
                .flat_map(|evaluation| evaluation.records()),
        );
        let mut records: BTreeMap<Account, Vec<Record>> = (zones.iter())
            .map(|&zone| (zone.clone(), Vec::new()))
            .collect();
        for (name, record) in listed {
            records.entry(zone(name)?.clone()).or_default().push(record);
        }
        Ok(Addressed { records, pending })
    }
}

/// Returns the record type for `address` unless it is [local](schema::edge::local): `A` for
/// IPv4 and `AAAA` for IPv6.
fn kind(address: IpAddr) -> Option<Kind> {
    if schema::edge::local(address) {
        return None;
    }
    Some(match address {
        IpAddr::V4(_) => Kind::A,
        IpAddr::V6(_) => Kind::Aaaa,
    })
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::collections::{BTreeMap, BTreeSet};
    use std::net::{IpAddr, Ipv4Addr};

    use schema::provider::dns::{Kind, Record};
    use serde_json::json;

    use crate::fixture::*;
    use crate::*;

    /// A public IPv4 address of exeter.
    const PUBLIC: IpAddr = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7));

    #[test]
    fn a_hostname_points_at_each_edges_public_addresses() {
        let fixture = Fixture::new();
        let known = [
            "203.0.113.7",
            "2001:db8::7",
            "10.0.0.7",
            "fe80::7",
            "100.64.0.7",
        ];
        let known = known.map(|address| address.parse().expect("an address"));
        let addresses = BTreeMap::from([(EXETER, known.to_vec())]);
        let addressed = fixture.manifest().records(&addresses, &BTreeSet::new());
        let zone = fixture.account(&CLOUDFLARE, HOSTNAME.as_str());
        let records = &addressed.expect("the records").records[&zone];
        let addressing = |record: &&Record| matches!(record.kind, Kind::A | Kind::Aaaa);
        let pointed: Vec<&Record> = records.iter().filter(addressing).collect();
        let record = |name: &str, kind, value: &str| Record {
            name: name.to_owned(),
            kind,
            value: value.to_owned(),
        };
        let hostname = HOSTNAME;
        let names = [
            hostname.as_str(),
            "mail.example.org",
            RELAY,
            "site.example.org",
        ];
        let expected: Vec<Record> = names
            .into_iter()
            .flat_map(|name| {
                [
                    record(name, Kind::A, "203.0.113.7"),
                    record(name, Kind::Aaaa, "2001:db8::7"),
                ]
            })
            .collect();
        assert_eq!(pointed, expected.iter().collect::<Vec<_>>());
    }

    #[test]
    fn the_relays_name_points_at_the_host_that_serves_it_alone() {
        let mut fixture = Fixture::new();
        fixture.host(&ARM).roles.insert(Role::Edge);
        let other: IpAddr = "203.0.113.8".parse().expect("an address");
        let addresses = BTreeMap::from([(EXETER, vec![PUBLIC]), (ARM, vec![other])]);
        let addressed = fixture.manifest().records(&addresses, &BTreeSet::new());
        let zone = fixture.account(&CLOUDFLARE, HOSTNAME.as_str());
        let records = &addressed.expect("the records").records[&zone];
        let values = |name: &str| -> BTreeSet<&str> {
            let named = records.iter().filter(|record| record.name == name);
            named.map(|record| record.value.as_str()).collect()
        };
        assert_eq!(values(RELAY), BTreeSet::from(["203.0.113.7"]));
        let both = BTreeSet::from(["203.0.113.7", "203.0.113.8"]);
        assert_eq!(values("site.example.org"), both);
    }

    #[test]
    fn a_record_goes_to_its_longest_suffix_zone() {
        let mut fixture = Fixture::new();
        let zones = fixture.locket().accounts.entry(CLOUDFLARE).or_default();
        zones.insert("mail.example.org".to_owned(), json!({}));
        let addresses = BTreeMap::from([(EXETER, vec![PUBLIC])]);
        let awaited = BTreeSet::new();
        let addressed = fixture
            .manifest()
            .records(&addresses, &awaited)
            .expect("the records");
        let names = |zone: &str| {
            let records = addressed.records[&fixture.account(&CLOUDFLARE, zone)].iter();
            records
                .map(|record| record.name.as_str())
                .collect::<BTreeSet<_>>()
        };
        let hostname = HOSTNAME;
        let example = BTreeSet::from([
            "_dmarc.example.org",
            hostname.as_str(),
            RELAY,
            "site.example.org",
        ]);
        assert_eq!(names(hostname.as_str()), example);
        assert_eq!(
            names("mail.example.org"),
            BTreeSet::from(["mail.example.org"])
        );
        fixture.locket().accounts.clear();
        let records = fixture.manifest().records(&addresses, &awaited);
        assert_matches!(records, Err(Error::Unzoned(name)) if name == HOSTNAME);
    }

    #[test]
    fn a_name_of_an_edge_being_created_is_pending() {
        let fixture = Fixture::new();
        let awaited = BTreeSet::from([EXETER]);
        let addressed = fixture.manifest().records(&BTreeMap::new(), &awaited);
        let pending = |name: &str| Pending {
            name: name.parse().expect("a hostname"),
            host: EXETER,
            vendor: CLOUDFLARE,
            account: HOSTNAME.to_string(),
        };
        let hostname = HOSTNAME;
        let names = [
            hostname.as_str(),
            "mail.example.org",
            RELAY,
            "site.example.org",
        ];
        assert_eq!(addressed.expect("the records").pending, names.map(pending));
    }

    #[test]
    fn a_name_with_no_addressed_edge_is_refused() {
        let fixture = Fixture::new();
        let addressed = fixture
            .manifest()
            .records(&BTreeMap::new(), &BTreeSet::new());
        assert_matches!(addressed, Err(Error::Unaddressed(name)) if name == HOSTNAME);
    }

    #[test]
    fn records_alone_give_a_name_no_address() {
        let fixture = Fixture::new();
        let addresses = BTreeMap::from([(EXETER, vec![PUBLIC])]);
        let addressed = fixture.manifest().records(&addresses, &BTreeSet::new());
        let zone = fixture.account(&CLOUDFLARE, HOSTNAME.as_str());
        let records = &addressed.expect("the records").records[&zone];
        let dmarc = records
            .iter()
            .filter(|record| record.name == "_dmarc.example.org");
        let expected = Record {
            name: "_dmarc.example.org".to_owned(),
            kind: Kind::Txt,
            value: "v=DMARC1; p=reject".to_owned(),
        };
        assert_eq!(dmarc.collect::<Vec<_>>(), [&expected]);
    }
}
