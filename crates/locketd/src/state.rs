//! What a host derives from the log, and what it publishes about itself.

use std::{collections::BTreeMap, path::Path};

use locket_core::{
    Batch, Configuration, Event, HostName, Key, Log, Page, Position, PublicKey, Record, Signed,
};

type Published = (Position, Configuration);

/// The configurations that a holder of the locket's key has published, in their order.
#[derive(Default)]
pub(crate) struct Configurations(Vec<Published>);

impl Configurations {
    // r[key.authority]
    /// Adds the configuration of `event`, unless it has another signature or a lower number than
    /// the current one.
    pub(crate) fn add(&mut self, event: &Event, locket: &PublicKey) {
        let signed = event.decode::<Signed<Configuration>>().ok().flatten();
        match signed.and_then(|signed| signed.verify(locket).ok()) {
            Some(new) if self.current().is_none_or(|current| current.number <= new.number) => {
                self.0.push((event.position, new));
            }
            _ => tracing::warn!("the configuration at {} is not valid", event.position),
        }
    }

    /// Returns the last configuration.
    pub(crate) fn current(&self) -> Option<&Configuration> {
        self.0.last().map(|(_, configuration)| configuration)
    }

    // r[host.apps]
    /// Returns the last configuration in which `host` has the system `path`.
    pub(crate) fn with_system(&self, host: &HostName, path: &Path) -> Option<&Published> {
        self.0.iter().rfind(|(_, it)| it.hosts.get(host).is_some_and(|it| it.path == path))
    }
}

/// Makes the values of the type `T` below `prefix` equal to `values`, which are given by their ids.
pub(crate) async fn publish<T: Record>(log: &impl Log, prefix: &str, values: BTreeMap<String, T>) {
    loop {
        let page = log.read(&[Key::of::<T>(prefix)], None).await;
        let batch = changes(&page, prefix, &values);
        if batch.events.is_empty() || log.append(batch).await.is_ok() {
            return;
        }
    }
}

fn changes<T: Record>(current: &Page, prefix: &str, values: &BTreeMap<String, T>) -> Batch {
    let mut batch = Batch::after(current.position);
    for (id, value) in values {
        batch.publish(id, Some(value));
    }
    for Event { key, value, .. } in &current.events {
        match batch.events.get(key) {
            Some(new) if new == value => drop(batch.events.remove(key)),
            None if key.id() != prefix => drop(batch.events.insert(key.clone(), None)),
            _ => {}
        }
    }
    batch
}

#[cfg(test)]
mod tests {
    use locket_core::{Author, Connected, Encoded, Failed, SecretKey, System};
    use locket_log::{Store, storage};

    use super::*;

    fn event(position: u64, signer: &SecretKey, number: u64, path: &str) -> Event {
        let system = System {
            id: signer.public(),
            path: path.into(),
            cached: Vec::new(),
            archives: Vec::new(),
            secrets: BTreeMap::new(),
        };
        let configuration = Configuration {
            number,
            hosts: [("server".parse().unwrap(), system)].into(),
            declared: Encoded::new(&()),
            commit: String::new(),
        };
        Event {
            key: Key::of::<Signed<Configuration>>(""),
            value: Some(Encoded::new(&Signed::new(&configuration, signer))),
            position: position.into(),
            time: "2026-12-26T00:00:00Z".parse().unwrap(),
            author: Author::Locket,
        }
    }

    // r[key.authority] r[host.apps]
    #[test]
    fn a_configuration_is_signed_and_not_older() {
        let (locket, other) = (SecretKey::generate(), SecretKey::generate());
        let mut configurations = Configurations::default();
        for event in [
            event(1, &locket, 1, "/a"),
            event(2, &locket, 2, "/a"),
            event(3, &locket, 3, "/b"),
            event(4, &other, 4, "/c"),
            event(5, &locket, 2, "/c"),
        ] {
            configurations.add(&event, &locket.public());
        }
        assert_eq!(configurations.current().unwrap().number, 3);

        // The apps are those of the last configuration with the system that runs.
        let host = "server".parse().unwrap();
        let number = |path| {
            configurations.with_system(&host, Path::new(path)).map(|(at, it)| (*at, it.number))
        };
        assert_eq!(number("/a"), Some((2.into(), 2)));
        assert_eq!(number("/b"), Some((3.into(), 3)));
        assert_eq!(number("/c"), None);
    }

    #[tokio::test]
    async fn published_values_replace_those_below_the_prefix() {
        let store = Store::open(storage("memory:///", None).unwrap()).await.unwrap();
        let log = store.ordered(Author::Host("server".parse().unwrap()));
        let failed =
            |id: &str, reason: &str| (id.to_owned(), Failed { reason: reason.into(), event: None });
        let values = async || {
            let events = log.read(&[Key::ALL], None).await.events;
            let value = |event: &Event| (event.key.id().to_owned(), event.position);
            events.iter().map(value).collect::<BTreeMap<_, _>>()
        };
        // The app `server` has the name of the host.
        publish(&log, "server", [failed("server", "app")].into()).await;
        publish(&log, "other", [failed("other/a", "1")].into()).await;
        publish(&log, "server", [failed("server/a", "1"), failed("server/b", "1")].into()).await;
        let before = values().await;

        publish(&log, "server", [failed("server/a", "1"), failed("server/c", "1")].into()).await;
        let after = values().await;
        assert_eq!(after.keys().collect::<Vec<_>>(), ["other/a", "server", "server/a", "server/c"]);
        assert_eq!(before["server/a"], after["server/a"]);

        publish(&log, "server", [failed("server/a", "2"), failed("server/c", "1")].into()).await;
        assert!(values().await["server/a"] > after["server/a"]);
        publish::<Connected>(&log, "", BTreeMap::new()).await;
        assert_eq!(values().await.len(), 4);
    }
}
