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

use schema::interface::DNS;
use schema::provider::dns::{Kind, Record};
use schema::{Hostname, Name};

use crate::{Account, Error, Manifest, Role, declare};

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
    /// `evaluated` computes them. Each hostname that an app or a module serves, and the relay's
    /// hostname, points at each edge's addresses in `addresses`. A record for an edge in `awaited`,
    /// whose addresses are not yet observed, is pending. `release` contains the settings of each
    /// component of locket's release; their worlds name the vendors that publish records.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unaddressed`] for a name with no edge that has a public address or is
    /// awaited, and [`Error::Unzoned`] for a record, or a pending name, that no zone contains.
    pub fn records(
        &self,
        addresses: &BTreeMap<Name, Vec<String>>,
        awaited: &BTreeSet<Name>,
    ) -> Result<Addressed, Error> {
        let Manifest {
            files,
            locket,
            release,
            evaluated,
        } = *self;
        let evaluations = declare::evaluations(locket, evaluated);
        let apps = locket.apps.values().flat_map(|app| app.hostnames.iter());
        let served = evaluations
            .values()
            .flat_map(|evaluation| evaluation.served())
            .map(|(name, _)| name);
        let relay = locket.relay.as_ref().and_then(|relay| relay.host_str());
        let relay = relay.and_then(|host| host.parse::<Hostname>().ok());
        let names: BTreeSet<&Hostname> = apps.chain(served).chain(&relay).collect();
        let zones: Vec<&Account> = (files.accounts.iter())
            .filter(|account| {
                (release.get(&account.vendor))
                    .is_some_and(|stated| stated.world.exports.iter().any(|export| export == DNS))
            })
            .collect();
        // The zone that is the longest suffix of `name`.
        let zone = |name: &Hostname| -> Result<&Account, Error> {
            let held = (zones.iter())
                .filter(|zone| {
                    name == zone.name.as_str() || name.ends_with(&format!(".{}", zone.name))
                })
                .max_by_key(|zone| zone.name.len());
            held.copied().ok_or_else(|| Error::Unzoned(name.clone()))
        };
        let edges: Vec<&Name> = locket.with(Role::Edge).collect();
        let mut stated = Vec::new();
        let mut pending = Vec::new();
        for name in names {
            let mut pointed = false;
            for &host in &edges {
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
                let held = addresses.get(host).into_iter().flatten();
                for (kind, address) in held.filter_map(|address| Some((public(address)?, address)))
                {
                    let record = Record {
                        name: name.to_string(),
                        kind,
                        value: address.clone(),
                    };
                    stated.push((name, record));
                    pointed = true;
                }
            }
            if !pointed {
                return Err(Error::Unaddressed(name.clone()));
            }
        }
        stated.extend(
            evaluations
                .values()
                .flat_map(|evaluation| evaluation.records()),
        );
        let mut records: BTreeMap<Account, Vec<Record>> = (zones.iter())
            .map(|&zone| (zone.clone(), Vec::new()))
            .collect();
        for (name, record) in stated {
            records.entry(zone(name)?.clone()).or_default().push(record);
        }
        Ok(Addressed { records, pending })
    }
}

/// Returns the record type for `address` if it is a public address: `A` for IPv4 and `AAAA` for
/// IPv6. Returns `None` for a private, loopback, link-local or unspecified address, or for text
/// that is not an address.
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
    use std::collections::{BTreeMap, BTreeSet};

    use schema::provider::dns::{Kind, Record};

    use crate::fixture::*;
    use crate::*;

    #[test]
    fn a_hostname_points_at_each_edges_public_addresses() {
        let fixture = Fixture::new();
        let held = ["203.0.113.7", "2001:db8::7", "10.0.0.7", "fe80::7"];
        let addresses = BTreeMap::from([(EXETER, held.map(str::to_owned).to_vec())]);
        let addressed = fixture.manifest().records(&addresses, &BTreeSet::new());
        let zone = fixture.files.account(&CLOUDFLARE, HOSTNAME.as_str());
        let records = &addressed.expect("the records").records[zone.expect("the zone")];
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
        let stated: Vec<Record> = names
            .into_iter()
            .flat_map(|name| {
                [
                    record(name, Kind::A, "203.0.113.7"),
                    record(name, Kind::Aaaa, "2001:db8::7"),
                ]
            })
            .collect();
        assert_eq!(pointed, stated.iter().collect::<Vec<_>>());
    }

    #[test]
    fn a_record_goes_to_its_longest_suffix_zone() {
        let mut fixture = Fixture::new();
        let account = |name: &str| Account {
            vendor: CLOUDFLARE,
            name: name.to_owned(),
            at: At::Command {
                file: String::new(),
            },
        };
        fixture.files.accounts.insert(account("mail.example.org"));
        let addresses = BTreeMap::from([(EXETER, vec!["203.0.113.7".to_owned()])]);
        let made = BTreeSet::new();
        let addressed = fixture
            .manifest()
            .records(&addresses, &made)
            .expect("the records");
        let names = |zone: &str| {
            let records = addressed.records[&account(zone)].iter();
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
        fixture.files.accounts.clear();
        let unzoned = Error::Unzoned(HOSTNAME);
        assert_eq!(fixture.manifest().records(&addresses, &made), Err(unzoned));
    }

    #[test]
    fn a_name_of_an_edge_being_made_is_pending() {
        let fixture = Fixture::new();
        let made = BTreeSet::from([EXETER]);
        let addressed = fixture.manifest().records(&BTreeMap::new(), &made);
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
        assert_eq!(addressed, Err(Error::Unaddressed(HOSTNAME)));
    }

    #[test]
    fn records_alone_give_a_name_no_address() {
        let fixture = Fixture::new();
        let addresses = BTreeMap::from([(EXETER, vec!["203.0.113.7".to_owned()])]);
        let addressed = fixture.manifest().records(&addresses, &BTreeSet::new());
        let zone = fixture.files.account(&CLOUDFLARE, HOSTNAME.as_str());
        let records = &addressed.expect("the records").records[zone.expect("the zone")];
        let dmarc = records
            .iter()
            .filter(|record| record.name == "_dmarc.example.org");
        let stated = Record {
            name: "_dmarc.example.org".to_owned(),
            kind: Kind::Txt,
            value: "v=DMARC1; p=reject".to_owned(),
        };
        assert_eq!(dmarc.collect::<Vec<_>>(), [&stated]);
    }
}
