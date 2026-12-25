//! `cloudflare`: makes DNS records, and a zone's settings, in the zones of Cloudflare.
//!
//! A place is a zone. Its resources are its records, as sets of one name and type, its settings, and its bot
//! management.

mod client;
mod dns;

use std::cell::RefCell;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use controller::{Change, Controller, Facts, Found, Permit, Resources, changed};
use futures::future::try_join_all;
use futures::try_join;
use http::Method;
use locket::schema::dns::Kind;
use locket::schema::kernel::Status;
use locket::schema::proxy::local;
use locket::schema::setting::LOCKET_ID;
use locket::schema::{Error, Name, Result};
use locket::{Declared, setting};
use provider::http::Write;
use provider::settings;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::client::Client;
use crate::dns::{Set, Stored, resource};

controller::export!(Cloudflare::default());

#[derive(Debug, Default)]
struct Cloudflare {
    /// The id of each zone, by its name, as it was last found.
    zones: RefCell<BTreeMap<String, String>>,
}

/// The resources of a zone, by name.
type Zone = BTreeMap<String, Wanted>;

#[derive(Debug, Clone, PartialEq)]
enum Wanted {
    Records(Set),
    /// The fields of a setting or of the bot management. One that is left out keeps Cloudflare's value.
    Fields(Map<String, Value>),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
enum State {
    /// The values of the records of one name and type, and the id of each.
    Records {
        values: Vec<String>,
        #[serde(skip)]
        ids: Vec<String>,
    },
    /// The fields of a setting or of the bot management.
    Fields(Map<String, Value>),
}

impl Controller for Cloudflare {
    const NAME: Name = Name::from_static("cloudflare");

    type Wanted = Zone;
    type State = State;
    type Step = Write;

    async fn wanted(&self, declared: &Declared, facts: &Facts) -> Result<BTreeMap<String, Zone>> {
        let zones = declared.declaration.resources.get(&Cloudflare::NAME);
        let zones: Vec<_> = zones.into_iter().flatten().collect();
        let mut addresses = BTreeMap::new();
        for (name, host) in zones.iter().flat_map(|(_, resources)| *resources) {
            if name.starts_with("address ") {
                let host: Name = settings(name, host)?;
                if let Entry::Vacant(unknown) = addresses.entry(host) {
                    let known = addresses_of(unknown.key(), facts).await?;
                    unknown.insert(known);
                }
            }
        }
        let mark = provider::mark()?;
        let zones = zones.into_iter();
        let zones = zones
            .map(|(zone, resources)| Ok((zone.clone(), wanted(resources, &addresses, &mark)?)));
        zones.collect()
    }

    async fn find(&self, name: &str, wanted: &Zone) -> Result<Resources<State>> {
        let client = Client::open().await?;
        let zone = client.zone(name).await?;
        let fields = wanted.iter();
        let fields = fields.filter(|(_, wanted)| matches!(wanted, Wanted::Fields(_)));
        let fields = fields.map(async |(resource, _)| {
            let path = [&["zones", &zone][..], &path(resource).1].concat();
            let found = client.find(&path).await?;
            let found = found.map(|found| Found::ours(State::Fields(found)));
            Ok::<_, Error>(found.map(|found| (resource.clone(), found)))
        });
        let path = ["zones", zone.as_str(), "dns_records"];
        let records = client.list::<Stored>(&path, &[]);
        let (records, fields) = try_join!(records, try_join_all(fields))?;
        let mut resources = dns::found(records, &setting(LOCKET_ID)?);
        resources.extend(fields.into_iter().flatten());
        self.zones.borrow_mut().insert(name.to_owned(), zone);
        Ok(resources)
    }

    /// Deletes records first: a name takes no address beside an alias.
    fn plan(zone: &Zone, found: &Resources<State>) -> Vec<Change<State, Write>> {
        let deleted = found.iter().filter_map(|(resource, found)| {
            let State::Records { ids, .. } = &found.state else {
                return None;
            };
            let deletes = ids.iter().map(|id| delete(id)).collect();
            (!zone.contains_key(resource)).then(|| Change::delete(resource, deletes))
        });
        let changed = zone.iter().filter_map(|(resource, wanted)| match wanted {
            Wanted::Records(set) => set_of(resource, set, found),
            Wanted::Fields(wanted) => fields(resource, wanted, found),
        });
        deleted.chain(changed).collect()
    }

    async fn make(&self, zone: &str, step: &Write, permit: &Permit) -> Result<()> {
        let zone = self.zones.borrow().get(zone).cloned();
        let zone = zone.ok_or_else(|| Error::Retry("the zone is not found yet".to_owned()))?;
        Client::open().await?.write(permit, &zone, step).await
    }
}

/// Returns the public addresses of `host`, or [`Error::Retry`] while it has none.
async fn addresses_of(host: &Name, facts: &Facts) -> Result<BTreeSet<IpAddr>> {
    let status = facts.get::<Status>(host).await?;
    let addresses = status.map(|status| status.addresses).unwrap_or_default();
    let public = addresses.into_iter().filter(|&address| !local(address));
    let public: BTreeSet<IpAddr> = public.collect();
    match public.is_empty() {
        true => Err(Error::Retry(format!("`{host}` has no public address yet"))),
        false => Ok(public),
    }
}

fn delete(id: &str) -> Write {
    Write::new(Method::DELETE, &["dns_records", id], None)
}

/// Returns the method that writes the fields of `resource`, and their path below the zone's.
fn path(resource: &str) -> (Method, Vec<&str>) {
    match resource.strip_prefix("setting ") {
        Some(id) => (Method::PATCH, vec!["settings", id]),
        None => (Method::PUT, vec!["bot_management"]),
    }
}

/// Returns the change of `resource` to the records of `set`, if they differ.
fn set_of(resource: &str, set: &Set, found: &Resources<State>) -> Option<Change<State, Write>> {
    let state = |resource: &str| found.get(resource).map(|found| &found.state);
    let mut missing = set.clone();
    if let Some(State::Records { values, .. }) = state(&dns::other(resource)) {
        missing.values.retain(|value| !values.contains(value));
    }
    let steps = records(&missing, state(resource));
    let to = State::Records {
        values: set.values.iter().cloned().collect(),
        ids: Vec::new(),
    };
    let change = (!steps.is_empty()).then(|| Change::to(resource, to, steps))?;
    Some(match excluding(set, found) {
        Some(other) => change.refused(format!(
            "`{other}` is not this locket's, and a name has either an alias or addresses"
        )),
        None => change,
    })
}

/// Returns the writes that turn `found` into the records of `set`: each record with a value that is not
/// wanted takes one that is missing, before any is created or deleted.
fn records(set: &Set, found: Option<&State>) -> Vec<Write> {
    let (values, ids) = match found {
        Some(State::Records { values, ids }) => (values.as_slice(), ids.as_slice()),
        _ => (&[][..], &[][..]),
    };
    let missing = set.values.iter().filter(|value| !values.contains(value));
    let unwanted = values
        .iter()
        .zip(ids)
        .filter(|(value, _)| !set.values.contains(*value));
    let mut unwanted = unwanted.map(|(_, id)| id);
    let mut writes = Vec::new();
    for value in missing {
        let record = Some(set.record(value));
        writes.push(match unwanted.next() {
            Some(id) => Write::new(Method::PATCH, &["dns_records", id], record),
            None => Write::new(Method::POST, &["dns_records"], record),
        });
    }
    writes.extend(unwanted.map(|id| delete(id)));
    writes
}

/// Returns someone else's records beside which Cloudflare takes none of `set`: a name has either an alias
/// or addresses.
fn excluding(set: &Set, found: &Resources<State>) -> Option<String> {
    let kinds = match set.kind {
        Kind::Cname => &[Kind::A, Kind::Aaaa][..],
        Kind::A | Kind::Aaaa => &[Kind::Cname],
        Kind::Mx | Kind::Txt => &[],
    };
    let mut names = kinds.iter().map(|kind| resource(&set.name, kind.as_str()));
    names.find(|name| found.get(name).is_some_and(|found| !found.ours))
}

/// Returns the change of `resource` that writes those of its fields that differ from `wanted`.
fn fields(
    resource: &str,
    wanted: &Map<String, Value>,
    found: &Resources<State>,
) -> Option<Change<State, Write>> {
    let found = match found.get(resource).map(|found| &found.state) {
        Some(State::Fields(fields)) => Value::Object(fields.clone()),
        _ => Value::Null,
    };
    let differing = changed(&found, &Value::Object(wanted.clone()));
    let write = |(method, path): (Method, Vec<&str>)| {
        Write::new(method, &path, Some(Value::Object(differing.clone())))
    };
    let to = State::Fields(wanted.clone());
    (!differing.is_empty()).then(|| Change::to(resource, to, vec![write(path(resource))]))
}

/// Returns `resources` as they are made: the records of a name that points at a host, `address <name>`, have
/// the host's `addresses`. `mark` is the comment of each record.
fn wanted(
    resources: &BTreeMap<String, String>,
    addresses: &BTreeMap<Name, BTreeSet<IpAddr>>,
    mark: &str,
) -> Result<Zone> {
    let records = |name: &str, kind: Kind, values: Vec<String>| -> Result<(String, Wanted)> {
        let values = values.iter().map(|value| dns::value(kind, value));
        let set = Set {
            name: name.to_owned(),
            kind,
            values: values.collect::<Result<_>>()?,
            mark: mark.to_owned(),
        };
        Ok((resource(name, kind.as_str()), Wanted::Records(set)))
    };
    let mut zone = Zone::new();
    for (resource, text) in resources {
        match resource.split_once(' ') {
            Some(("address", name)) => {
                let host: Name = settings(resource, text)?;
                let (v4, v6): (Vec<&IpAddr>, Vec<&IpAddr>) = addresses[&host]
                    .iter()
                    .partition(|address| address.is_ipv4());
                for (kind, own) in [(Kind::A, v4), (Kind::Aaaa, v6)] {
                    if !own.is_empty() {
                        let own = own.iter().map(ToString::to_string).collect();
                        zone.extend([records(name, kind, own)?]);
                    }
                }
            }
            Some(("record", record)) => {
                let (name, kind) = record.rsplit_once(' ').unwrap_or((record, ""));
                zone.extend([records(name, kind.parse()?, settings(resource, text)?)?]);
            }
            Some(_) => {
                let value = [("value".to_owned(), settings(resource, text)?)];
                zone.insert(
                    resource.clone(),
                    Wanted::Fields(value.into_iter().collect()),
                );
            }
            None => {
                zone.insert(resource.clone(), Wanted::Fields(settings(resource, text)?));
            }
        }
    }
    Ok(zone)
}

#[cfg(test)]
mod tests;
