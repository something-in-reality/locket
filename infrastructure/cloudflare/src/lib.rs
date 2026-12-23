//! `cloudflare`: makes the locket's DNS records, and what each zone's file configures, in the zones of
//! Cloudflare that the locket has.
//!
//! It is a [`Controller`] whose place is a zone, `accounts.cloudflare.<zone>`. Nobody calls it. A
//! zone's things are:
//!
//! | Thing | What it is | Whose |
//! |---|---|---|
//! | `record <name> <type>` | The records of one name and type | The locket's if each has its [mark](provider::mark) as its comment |
//! | `other record <name> TXT` | The texts of a name without the mark | Someone else's |
//! | `setting <id>` | A setting of the zone that its file configures | The zone's: never created or deleted |
//! | `bot-management` | The fields of the bot management that its file configures | The zone's |
//!
//! Each hostname that an app or a module serves points at the public addresses of the proxy, which
//! `proxy` reads from what its kernel publishes. A module's own records are the declaration's. A
//! record is made in the zone with the longest name that its own ends with.

mod client;
mod dns;
mod proxy;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use bindings::exports::locket::controller::look;
use bindings::exports::wasi::cli::run;
use controller::{Change, Controller, Found, Permit, Things, Whose, changed};
use http::Method;
use locket::schema::database::Position;
use locket::schema::declaration::Declaration;
use locket::schema::dns::{Kind, Record};
use locket::schema::proxy::Table;
use locket::schema::setting::LOCKET_ID;
use locket::schema::{Error, Name, Report, Result};
use locket::{Declared, setting};
use provider::http::Write;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::client::Client;
use crate::dns::{Set, Stored, thing};
use crate::proxy::Proxy;

/// The name of a zone's bot management as a thing.
const BOTS: &str = "bot-management";

/// The component, whose `wasi:cli/run` is the loop of the controller.
struct Component;

impl run::Guest for Component {
    async fn run() -> std::result::Result<(), ()> {
        let Err(error) = controller::run(Cloudflare::default()).await;
        eprintln!("{}", Report::new(&error));
        Err(())
    }
}

impl look::Guest for Component {
    async fn look(declaration: Vec<u8>) -> Result<Vec<Vec<u8>>> {
        controller::look(Cloudflare::default(), declaration).await
    }
}

/// The controller of the zones.
#[derive(Debug, Default)]
struct Cloudflare {
    proxy: Proxy,
    /// The id of each zone, by its name, as it was last found.
    zones: RefCell<BTreeMap<String, String>>,
}

/// What a zone's file configures. A setting or a field that it leaves out keeps Cloudflare's value.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case", default)]
struct Settings {
    settings: BTreeMap<String, Value>,
    bot_management: Map<String, Value>,
}

/// What is wanted of a zone.
#[derive(Debug, Clone, Default, PartialEq)]
struct Zone {
    /// The comment of each record, which marks it as the locket's.
    mark: String,
    /// The records, by the name of each set of them as a thing.
    records: BTreeMap<String, Set>,
    settings: Settings,
}

/// What there is of a thing.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
enum State {
    /// The values of the records of one name and type, and the id of each.
    Records {
        values: Vec<String>,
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

    async fn wanted(&self, declared: &Declared) -> Result<BTreeMap<String, Zone>> {
        let declaration = &declared.declaration;
        let served = served(declaration)?;
        let addresses = match &declaration.proxy {
            Some(proxy) if !served.is_empty() => self.proxy.addresses(proxy).await?,
            _ => BTreeSet::new(),
        };
        zones(declaration, &served, &addresses, &provider::mark()?)
    }

    async fn find(&self, name: &str, wanted: &Zone) -> Result<Things<State>> {
        let client = Client::open().await?;
        let zone = client.zone(name).await?;
        let records: Vec<Stored> = client.list(&["zones", &zone, "dns_records"], &[]).await?;
        let mut things = dns::found(records, &setting(LOCKET_ID)?);
        let mut fields = |thing: String, fields: Map<String, Value>| {
            things.insert(thing, Found::ours(State::Fields(fields)));
        };
        for id in wanted.settings.settings.keys() {
            if let Some(setting) = client.find(&["zones", &zone, "settings", id]).await? {
                fields(format!("setting {id}"), setting);
            }
        }
        if !wanted.settings.bot_management.is_empty() {
            let found = client.find(&["zones", &zone, "bot_management"]).await?;
            fields(BOTS.to_owned(), found.unwrap_or_default());
        }
        self.zones.borrow_mut().insert(name.to_owned(), zone);
        Ok(things)
    }

    /// Deletes records first: a name takes no address beside an alias.
    fn plan(zone: &Zone, found: &Things<State>) -> Vec<Change<Write>> {
        let deleted = found.iter().filter_map(|(thing, found)| {
            let State::Records { ids, .. } = &found.state else {
                return None;
            };
            let deletes = ids.iter().map(|id| delete(id)).collect();
            (!zone.records.contains_key(thing)).then(|| Change::delete(thing, deletes))
        });
        let records = zone.records.iter().filter_map(|(thing, set)| {
            let state = |thing: &str| found.get(thing).map(|found| &found.state);
            let mut missing = set.clone();
            if let Some(State::Records { values, .. }) = state(&dns::other(thing)) {
                missing.values.retain(|value| !values.contains(value));
            }
            let steps = records(&missing, state(thing), &zone.mark);
            let wanted = json!({ "values": set.values });
            let change = (!steps.is_empty()).then(|| Change::to(thing, &wanted, steps))?;
            Some(match excluding(set, found) {
                Some(other) => change.refused(format!(
                    "`{other}` is not this locket's, and a name has either an alias or addresses"
                )),
                None => change,
            })
        });
        let settings = zone.settings.settings.iter().filter_map(|(id, value)| {
            let wanted = Map::from_iter([("value".to_owned(), value.clone())]);
            let path = ["settings", id];
            fields(
                format!("setting {id}"),
                &wanted,
                found,
                Method::PATCH,
                &path,
            )
        });
        let bots = &zone.settings.bot_management;
        let bots = fields(
            BOTS.to_owned(),
            bots,
            found,
            Method::PUT,
            &["bot_management"],
        );
        deleted.chain(records).chain(settings).chain(bots).collect()
    }

    async fn make(&self, zone: &str, step: &Write, permit: &Permit) -> Result<()> {
        let zone = self.zones.borrow().get(zone).cloned();
        let zone = zone.ok_or_else(|| Error::Retry("the zone is not found yet".to_owned()))?;
        Client::open().await?.write(permit, &zone, step).await
    }

    async fn changed(&self) -> Position {
        self.proxy.changed().await
    }
}

/// Returns the deletion of the record `id`.
fn delete(id: &str) -> Write {
    Write::new(Method::DELETE, &["dns_records", id], None)
}

/// Returns the writes that turn `found` into the records of `set`, with the comment `mark`: each record
/// with a value that is not wanted takes one that is missing, before any is created or deleted.
fn records(set: &Set, found: Option<&State>, mark: &str) -> Vec<Write> {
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
        let record = Some(set.record(value, mark));
        writes.push(match unwanted.next() {
            Some(id) => Write::new(Method::PATCH, &["dns_records", id], record),
            None => Write::new(Method::POST, &["dns_records"], record),
        });
    }
    writes.extend(unwanted.map(|id| delete(id)));
    writes
}

/// Returns someone else's records beside which Cloudflare takes none of `set`, if there are any: a name
/// has either an alias or addresses.
fn excluding(set: &Set, found: &Things<State>) -> Option<String> {
    let kinds = match set.kind {
        Kind::Cname => &[Kind::A, Kind::Aaaa][..],
        Kind::A | Kind::Aaaa => &[Kind::Cname],
        Kind::Mx | Kind::Txt => &[],
    };
    let mut names = kinds.iter().map(|kind| thing(&set.name, kind.as_str()));
    names.find(|name| {
        let found = found.get(name);
        found.is_some_and(|found| found.whose == Whose::Theirs)
    })
}

/// Returns the change of the fields of `thing` to `wanted`, one write of those that differ to `path`,
/// or `None` where none does.
fn fields(
    thing: String,
    wanted: &Map<String, Value>,
    found: &Things<State>,
    method: Method,
    path: &[&str],
) -> Option<Change<Write>> {
    let found = match found.get(&thing).map(|found| &found.state) {
        Some(State::Fields(fields)) => Value::Object(fields.clone()),
        _ => Value::Null,
    };
    let differing = changed(&found, &Value::Object(wanted.clone()));
    let write = || Write::new(method, path, Some(Value::Object(differing.clone())));
    (!differing.is_empty()).then(|| Change::to(thing, wanted, vec![write()]))
}

/// Returns the hostnames that `declaration` serves.
fn served(declaration: &Declaration) -> Result<BTreeSet<String>> {
    let table = Table::of(declaration).map_err(|conflict| Error::Reject(conflict.to_string()))?;
    Ok(table.names().into_iter().map(ToString::to_string).collect())
}

/// Returns what is wanted of each zone of `declaration`, where each name of `served` points at
/// `addresses`, and each record has the comment `mark`.
///
/// # Errors
///
/// Returns [`Error::Reject`] for a zone whose settings do not parse, a record whose data is not of its
/// type, and a name that is in no zone.
fn zones(
    declaration: &Declaration,
    served: &BTreeSet<String>,
    addresses: &BTreeSet<IpAddr>,
    mark: &str,
) -> Result<BTreeMap<String, Zone>> {
    let accounts = declaration.accounts.get(&Cloudflare::NAME);
    let zones = accounts.into_iter().flatten().map(|(name, settings)| {
        let settings = serde_json::from_str(settings);
        let settings =
            settings.map_err(|error| Error::Reject(format!("zone `{name}`: {error}")))?;
        let zone = Zone {
            mark: mark.to_owned(),
            records: BTreeMap::new(),
            settings,
        };
        Ok((name.clone(), zone))
    });
    let mut zones = zones.collect::<Result<BTreeMap<String, Zone>>>()?;
    let pointed = served.iter().flat_map(|name| {
        let records = addresses.iter().map(|address| Record {
            kind: if address.is_ipv4() {
                Kind::A
            } else {
                Kind::Aaaa
            },
            value: address.to_string(),
        });
        records.map(|record| (name.clone(), record))
    });
    let declared = declaration.hosts.values().flat_map(|host| &host.records);
    let declared = declared.flat_map(|(name, records)| {
        records
            .iter()
            .map(|record| (name.to_string(), record.clone()))
    });
    for (name, Record { kind, value }) in pointed.chain(declared) {
        let within = |zone: &&String| {
            let label = name.strip_suffix(zone.as_str());
            label.is_some_and(|label| label.is_empty() || label.ends_with('.'))
        };
        let zone = zones
            .keys()
            .filter(within)
            .max_by_key(|zone| zone.len())
            .cloned();
        let zone = zone.and_then(|zone| zones.get_mut(&zone));
        let zone = zone.ok_or_else(|| {
            Error::Reject(format!(
                "no zone of `accounts.cloudflare` has the name `{name}`"
            ))
        })?;
        let set = zone
            .records
            .entry(thing(&name, kind.as_str()))
            .or_insert_with(|| Set {
                name: name.clone(),
                kind,
                values: BTreeSet::new(),
            });
        set.values.insert(dns::value(kind, &value)?);
    }
    Ok(zones)
}

/// The wit-bindgen bindings of the world in `world.wit`, and the export of [`Component`].
mod bindings {
    #![expect(
        unsafe_code,
        reason = "wit-bindgen generates the canonical ABI's unsafe glue"
    )]

    use super::Component;

    wit_bindgen::generate!({
        path: ["../../core/locket/wit", "world.wit"],
        world: "locket:cloudflare-component/cloudflare",
        with: {
            "locket:kernel/types@3.0.0": ::locket::types,
            "locket:kernel/host@3.0.0": ::locket::host,
            "locket:database/types@3.0.0": ::locket::database::types,
            "locket:database/read@3.0.0": ::locket::database::read,
            "locket:database/write@3.0.0": ::locket::database::write,
            "locket:key/open@3.0.0": ::locket::key::open,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:http/types@0.3.2": ::wasip3::http::types,
            "wasi:http/client@0.3.2": ::wasip3::http::client,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
        },
    });

    export!(Component with_types_in self);
}

#[cfg(test)]
mod tests;
