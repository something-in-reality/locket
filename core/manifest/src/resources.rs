//! What the providers make: the resources of the accounts, the hosts' machines, the locket's bucket, and the DNS
//! records of the locket's names.

use std::collections::{BTreeMap, BTreeSet};

use schema::declaration::{self, Places, Ports};
use schema::dns::Record;
use schema::{Hostname, Name};
use serde_json::{Value, json};

use crate::{Error, Machine, Manifest, Storage, declare};

/// The resources of each provider.
pub(crate) type Resources = BTreeMap<Name, Places>;

impl Manifest<'_> {
    /// Returns what each provider makes: the resources of its accounts, the machine of each host, the
    /// bucket of the storage, and in the zones the records of the hosts' modules and the
    /// address of each name that is `served`.
    pub(crate) fn resources(&self, served: &BTreeSet<&Hostname>) -> Result<Resources, Error> {
        let locket = &self.files.locket;
        let mut resources = locket.accounts.clone();
        for (name, host) in &locket.hosts {
            if let Some(machine) = &host.machine {
                self.has_place(name, machine)?;
                let places = resources.entry(machine.provider.clone()).or_default();
                let place = places.entry(machine.place.clone()).or_default();
                let made = self.machine(name, &machine.settings)?;
                place.insert(declaration::machine(name), json!(made));
            }
        }
        if let Some(Storage {
            address,
            bucket: Some(bucket),
        }) = &locket.storage
        {
            let places = resources.entry(bucket.provider.clone()).or_default();
            let place = places.entry(bucket.place.clone()).or_default();
            let (_, name) = address.split_once("://").unwrap_or(("", address));
            place.insert(declaration::bucket(name), bucket.settings.clone());
        }
        self.name(&mut resources, served)?;
        Ok(resources)
    }

    /// Checks that the provider of the machine of `host` has its place: an account that is configured, or a
    /// host that it runs on.
    fn has_place(&self, host: &Name, machine: &Machine) -> Result<(), Error> {
        let Machine {
            provider, place, ..
        } = machine;
        let accounts = self.files.locket.accounts.get(provider);
        let component = self.printed.components.get(provider);
        let runs_on = |on: &Name| on.as_str() == place;
        let has_place = accounts.is_some_and(|it| it.contains_key(place))
            || component.is_some_and(|it| it.hosts.iter().any(runs_on));
        match has_place {
            true => Ok(()),
            false => Err(Error::Placeless {
                host: host.clone(),
                provider: provider.clone(),
                place: place.clone(),
            }),
        }
    }

    /// Returns the settings of the machine of `host`, which are `settings` and what only the core knows.
    fn machine(&self, host: &Name, settings: &Value) -> Result<declaration::Machine<Value>, Error> {
        let locket = &self.files.locket;
        let image = self.printed.images.get(&locket.hosts[host].platform);
        let image = image.ok_or_else(|| Error::Imageless(host.clone()))?;
        let ports = match self.printed.hosts.get(host) {
            Some(evaluation) if locket.proxy.as_ref() == Some(host) => evaluation.firewall.clone(),
            _ => Ports::default(),
        };
        Ok(declaration::Machine {
            ports,
            image: image.into(),
            settings: settings.clone(),
        })
    }

    /// Adds the records of each name to its zone ([`zones`]), whichever provider's. A locket without a zone
    /// has its names from elsewhere.
    fn name(&self, resources: &mut Resources, served: &BTreeSet<&Hostname>) -> Result<(), Error> {
        let locket = &self.files.locket;
        let has_zones = |provider: &Name| {
            let component = self.printed.components.get(provider);
            component.is_some_and(|component| component.zones)
        };
        let providers = resources
            .iter_mut()
            .filter(|(provider, _)| has_zones(provider));
        let mut every: Vec<_> = providers.flat_map(|(_, zones)| zones).collect();
        if every.is_empty() {
            return Ok(());
        }
        let mut add = |name: &Hostname, record: String, value: Value| {
            let mut zones = zones(&mut every, name).peekable();
            if zones.peek().is_none() {
                return Err(Error::Zoneless(name.clone()));
            }
            for zone in zones {
                match (zone.get_mut(&record), &value) {
                    (Some(Value::Array(values)), Value::Array(more)) => {
                        values.extend_from_slice(more);
                    }
                    _ => drop(zone.insert(record.clone(), value.clone())),
                }
            }
            Ok(())
        };
        if let Some(proxy) = &locket.proxy {
            for name in served {
                add(name, format!("address {name}"), json!(proxy))?;
            }
        }
        let evaluations = declare::evaluations(locket, self.printed);
        for (name, records) in evaluations.values().flat_map(|host| &host.records) {
            for Record { kind, value } in records {
                add(name, format!("record {name} {kind}"), json!([value]))?;
            }
        }
        Ok(())
    }
}

/// Returns the zone of `name`: the one with the longest name that `name` ends with, of each provider that has
/// it.
fn zones<'a, T>(
    zones: &'a mut [(&String, &mut T)],
    name: &Hostname,
) -> impl Iterator<Item = &'a mut T> {
    let within = |zone: &str| {
        let label = name.as_str().strip_suffix(zone);
        label.is_some_and(|label| label.is_empty() || label.ends_with('.'))
    };
    let names = zones.iter().map(|(zone, _)| zone.as_str());
    let longest = names
        .filter(|zone| within(zone))
        .max_by_key(|zone| zone.len());
    let longest = longest.map(str::to_owned);
    let zones = zones.iter_mut();
    let zones = zones.filter(move |(zone, _)| Some(*zone) == longest.as_ref());
    zones.map(|(_, zone)| &mut **zone)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_is_made_in_the_zone_with_the_longest_name_that_its_own_ends_with() {
        let names = ["example.org", "mail.example.org", "example.org"].map(str::to_owned);
        let mut places = [0, 1, 2];
        let mut every: Vec<_> = names.iter().zip(&mut places).collect();
        let mut of = |name: &str| {
            let name = name.parse().expect("a hostname");
            zones(&mut every, &name)
                .map(|place| *place)
                .collect::<Vec<_>>()
        };
        assert_eq!(of("example.org"), [0, 2]);
        assert_eq!(of("in.mail.example.org"), [1]);
        assert_eq!(of("voicemail.example.org"), [0, 2]);
        assert!(of("example.net").is_empty());
    }
}
