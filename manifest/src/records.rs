//! The DNS records of the locket's names, and the zone each goes to.
//!
//! Each name the locket serves, an app's or one a module serves by its ports, points at each
//! edge: an `A` record to each of the host's public IPv4 addresses and an `AAAA` record to each
//! public IPv6 one, as its machine's provider lists them. A host this deploy makes has none yet:
//! its names are [`Pending`], and their records are derived again once it is made. Each record a
//! module states is published beside them. A record goes to the zone whose name is its name's
//! longest suffix: an account of a vendor whose provider publishes names.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use schema::Name;
use schema::deploy::Evaluated;
use schema::interface::DNS;
use schema::provider::dns::{Kind, Record};

use crate::{Error, Files, Locket, Role, Stated};

/// A name that points at a host this deploy makes, whose address is known once it is made.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pending {
    /// The name.
    pub name: String,
    /// The host.
    pub host: Name,
    /// The vendor whose zone holds the name, which publishes its records once the host is made.
    pub vendor: Name,
    /// The zone: the account of the vendor's that holds the name.
    pub account: String,
}

/// The records of the locket's names, by the vendor and the zone that holds each, and the names
/// that wait for a host to be made.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Addressed {
    /// Each record, by the vendor that publishes it and then its zone, in order: each zone of a
    /// vendor that publishes names, with none where it holds no record.
    pub records: BTreeMap<Name, BTreeMap<String, Vec<Record>>>,
    /// Each name that points at a host `made` holds.
    pub pending: Vec<Pending>,
}

/// Returns the records of the names of the locket `locket` of `files`, as `evaluated` states
/// its hosts', each name an app or a module serves and the relay's pointing at each edge from the
/// addresses `addresses` holds of it; an edge `made` holds is pending. `release` holds what each component of locket's release states,
/// whose worlds name the vendors that publish names.
///
/// # Errors
///
/// Returns [`Error::Unaddressed`] for a name no edge has a public address of or is made, and
/// [`Error::Unzoned`] for a record, or a pending name, no zone holds.
pub fn records(
    files: &Files,
    locket: &Locket,
    release: &BTreeMap<Name, Stated>,
    evaluated: &Evaluated,
    addresses: &BTreeMap<Name, Vec<String>>,
    made: &BTreeSet<Name>,
) -> Result<Addressed, Error> {
    let networks = locket.hosts.keys().filter_map(|name| {
        let configuration = files.configuration(&locket.name, name);
        let (_, evaluation) = evaluated
            .hosts
            .iter()
            .find(|(evaluated, _)| *evaluated == configuration)?;
        Some(&evaluation.network)
    });
    let networks: Vec<_> = networks.flatten().collect();
    let apps = locket.apps.values().flat_map(|app| app.names.iter());
    let served = networks
        .iter()
        .filter(|network| !network.ports.is_empty())
        .map(|network| &network.name);
    let relay = locket.relay.as_ref().and_then(|relay| relay.host_str());
    let relay = relay.map(str::to_owned);
    let names: BTreeSet<&String> = apps.chain(served).chain(&relay).collect();
    let zones: Vec<(&Name, &String)> = files
        .accounts
        .iter()
        .filter(|(vendor, _)| {
            release
                .get(*vendor)
                .is_some_and(|stated| stated.world.exports.iter().any(|export| export == DNS))
        })
        .flat_map(|(vendor, accounts)| accounts.keys().map(move |zone| (vendor, zone)))
        .collect();
    // The vendor and the zone that is the longest suffix of `name`.
    let zone = |name: &str| -> Result<(Name, String), Error> {
        let held = zones
            .iter()
            .filter(|(_, zone)| name == zone.as_str() || name.ends_with(&format!(".{zone}")))
            .max_by_key(|(_, zone)| zone.len());
        let (vendor, zone) = held.ok_or_else(|| Error::Unzoned(name.to_owned()))?;
        Ok(((*vendor).clone(), (*zone).clone()))
    };
    let edges: Vec<&Name> = locket.with(Role::Edge).collect();
    let mut stated = Vec::new();
    let mut pending = Vec::new();
    for name in names {
        let mut pointed = false;
        for &host in &edges {
            if made.contains(host) {
                let (vendor, account) = zone(name)?;
                pending.push(Pending {
                    name: name.clone(),
                    host: host.clone(),
                    vendor,
                    account,
                });
                pointed = true;
                continue;
            }
            let held = addresses.get(host).into_iter().flatten();
            for (kind, address) in held.filter_map(|address| Some((public(address)?, address))) {
                stated.push(Record {
                    name: name.clone(),
                    kind,
                    value: address.clone(),
                });
                pointed = true;
            }
        }
        if !pointed {
            return Err(Error::Unaddressed(name.clone()));
        }
    }
    stated.extend(
        networks
            .iter()
            .flat_map(|network| network.records.iter().cloned()),
    );
    let mut records: BTreeMap<Name, BTreeMap<String, Vec<Record>>> = BTreeMap::new();
    for (vendor, zone) in &zones {
        let vendor = records.entry((*vendor).clone()).or_default();
        vendor.entry((*zone).clone()).or_default();
    }
    for record in stated {
        let (vendor, account) = zone(&record.name)?;
        let vendor = records.entry(vendor).or_default();
        vendor.entry(account).or_default().push(record);
    }
    Ok(Addressed { records, pending })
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
