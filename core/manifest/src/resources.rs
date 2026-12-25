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

    /// Adds the records of each name to the zone with the longest name that its own ends with. A locket
    /// without a zone has its names from elsewhere.
    fn name(&self, resources: &mut Resources, served: &BTreeSet<&Hostname>) -> Result<(), Error> {
        let locket = &self.files.locket;
        let has_zones = |provider: &&Name| {
            let component = self.printed.components.get(*provider);
            component.is_some_and(|component| component.zones)
        };
        let Some(provider) = locket.accounts.keys().find(has_zones) else {
            return Ok(());
        };
        let zones = resources.entry(provider.clone()).or_default();
        let zoneless = |name: &Hostname| Error::Zoneless(name.clone(), provider.clone());
        if let Some(proxy) = &locket.proxy {
            for name in served {
                let zone = zone(zones, name).ok_or_else(|| zoneless(name))?;
                zone.insert(format!("address {name}"), json!(proxy));
            }
        }
        let evaluations = declare::evaluations(locket, self.printed);
        for (name, records) in evaluations.values().flat_map(|host| &host.records) {
            let zone = zone(zones, name).ok_or_else(|| zoneless(name))?;
            for Record { kind, value } in records {
                let values = zone.entry(format!("record {name} {kind}"));
                let values = values.or_insert_with(|| json!([])).as_array_mut();
                values.expect("made as an array").push(json!(value));
            }
        }
        Ok(())
    }
}

/// Returns the zone with the longest name that `name` ends with.
fn zone<'a, T>(zones: &'a mut BTreeMap<String, T>, name: &Hostname) -> Option<&'a mut T> {
    let within = |(zone, _): &(&String, _)| {
        let label = name.as_str().strip_suffix(zone.as_str());
        label.is_some_and(|label| label.is_empty() || label.ends_with('.'))
    };
    let zones = zones.iter_mut().filter(within);
    let longest = zones.max_by_key(|(zone, _)| zone.len());
    longest.map(|(_, resources)| resources)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_is_made_in_the_zone_with_the_longest_name_that_its_own_ends_with() {
        let zones = ["example.org", "mail.example.org"];
        let mut zones: BTreeMap<String, &str> = zones.map(|name| (name.to_owned(), name)).into();
        let mut zone = |name: &str| {
            let name = name.parse().expect("a hostname");
            zone(&mut zones, &name).copied()
        };
        assert_eq!(zone("example.org"), Some("example.org"));
        assert_eq!(zone("in.mail.example.org"), Some("mail.example.org"));
        assert_eq!(zone("voicemail.example.org"), Some("example.org"));
        assert_eq!(zone("example.net"), None);
    }
}
