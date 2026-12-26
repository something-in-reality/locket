//! What a host derives from the log, and what it publishes about itself.

use std::collections::BTreeMap;

use locket_core::{Batch, Configuration, Event, Key, Log, Page, PublicKey, Record, Signed};

// r[key.authority]
/// Returns the configuration of `event`, if it is signed by the locket's key and does not have a
/// lower number than `last`.
pub(crate) fn accept(event: &Event, locket: &PublicKey, last: u64) -> Option<Configuration> {
    let signed = event.decode::<Signed<Configuration>>().ok().flatten();
    let configuration = signed.and_then(|signed| signed.verify(locket).ok());
    let accepted = configuration.filter(|configuration| configuration.number >= last);
    if accepted.is_none() {
        tracing::warn!("the configuration at {} is not valid", event.position);
    }
    accepted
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
    use locket_core::{Author, Connected, Encoded, Failed, SecretKey};
    use locket_log::{Store, storage};

    use super::*;

    // r[key.authority]
    #[test]
    fn a_configuration_is_signed_and_not_older() {
        let (locket, other) = (SecretKey::generate(), SecretKey::generate());
        let accepted = |signer: &SecretKey, number| {
            let (hosts, declared) = (BTreeMap::new(), Encoded::new(&()));
            let configuration = Configuration { number, hosts, declared, commit: String::new() };
            let event = Event {
                key: Key::of::<Signed<Configuration>>(""),
                value: Some(Encoded::new(&Signed::new(&configuration, signer))),
                position: 1.into(),
                time: "2026-12-26T00:00:00Z".parse().unwrap(),
                author: Author::Locket,
            };
            accept(&event, &locket.public(), 3).map(|configuration| configuration.number)
        };
        assert_eq!([2, 3, 4].map(|number| accepted(&locket, number)), [None, Some(3), Some(4)]);
        assert_eq!(accepted(&other, 4), None);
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
