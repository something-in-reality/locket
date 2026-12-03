//! An app's records: [`Entry`], a value of the app's state on one of its topics, and
//! [`Position`], how far the app has handled the log; [`Changelog`] and [`Positions`], their
//! folds. [`Load`] is a host's record of the apps it runs that failed to load, and [`Loads`] its
//! fold.
//!
//! An app's state is its own topics, `<app>/<name>`, each read as a Kafka Streams changelog
//! topic: the newest entry of a key is the key's value. A host hands the app a record, and commits
//! the entries it returns and its new `Position` in one batch, so the app's state and its position
//! move together.

use std::collections::{BTreeMap, BTreeSet};

use identity::{EndpointId, Format, Host, Id, Name};
use iroh_blobs::Hash;
use log::{Offset, Payload, Record};
use serde::{Deserialize, Serialize};

/// One value of an app's state on one of its topics: `key`'s value, or none where the entry
/// deletes the key, and every blob the value names.
///
/// The host keeps each blob a key's newest entry names, and reads an app only blobs named by the
/// records it hands it; a blob named only inside `value` is neither kept nor readable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// The key, as the app encodes it.
    pub key: Vec<u8>,
    /// The value, as the app encodes it, or none for a deleted key.
    pub value: Option<Vec<u8>>,
    /// The blobs the value names.
    pub blobs: Vec<Hash>,
}

impl Format for Entry {
    const NAME: &'static str = "an app's entry";
}

/// How far an app has handled one of its inputs: the offset of the newest record of `input` its
/// host has handed it and committed the outputs of, and the app's topics that commit wrote.
///
/// Appended in the batch of the entries it covers, so a host that restarts hands the app the
/// records of `input` after `handled` again, and none twice once committed. Each input has its
/// own, so a record a topic's fold delivers late is still handed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    /// The app.
    pub app: Name,
    /// The topic handed.
    pub input: String,
    /// The offset of the newest record of `input` handled.
    pub handled: Offset,
    /// The app's topics the batch wrote.
    pub topics: BTreeSet<String>,
}

impl Format for Position {
    const NAME: &'static str = "an app's position";
}

impl Payload for Position {
    const TOPIC: &'static str = "position";
}

/// A host's record of the apps it runs: each app that failed to load, with why; none when every
/// app loaded. The host is its author, and appends one as its process starts when it differs from
/// its newest, so its newest holds of the apps it runs now.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Load {
    /// Each app that failed to load, with why: its component failed to compile or link, or it
    /// exports no handler of what its file states.
    pub failed: BTreeMap<Name, String>,
}

impl Format for Load {
    const NAME: &'static str = "an app load";
}

impl Payload for Load {
    const TOPIC: &'static str = "load";
}

/// The `load` topic folded: each host's newest [`Load`], by its author.
#[derive(Debug, Clone, Default)]
pub struct Loads(BTreeMap<EndpointId, Record<Load>>);

impl Loads {
    /// Folds `record` in, unless its author's held record is as new.
    pub fn insert(&mut self, record: Record<Load>) {
        let held = self.0.get(&record.author);
        if held.is_none_or(|held| held.offset < record.offset) {
            self.0.insert(record.author, record);
        }
    }

    /// Returns the newest `Load` of `host`.
    #[must_use]
    pub fn of(&self, host: Id<Host>) -> Option<&Load> {
        let record = self.0.get(&EndpointId::from(host))?;
        Some(&record.payload)
    }
}

/// Returns the topic of `app`'s state named `name`: `<app>/<name>`.
#[must_use]
pub fn topic(app: &Name, name: &str) -> String {
    format!("{app}/{name}")
}

/// Returns whether `topic` is an app's: it holds a `/`, which no other topic does.
#[must_use]
pub fn is_app_topic(topic: &str) -> bool {
    topic.contains('/')
}

/// An app's topic folded: the newest entry of each key, a deleted key's included, so a record
/// delivered twice folds as once.
#[derive(Debug, Clone, Default)]
pub struct Changelog(BTreeMap<Vec<u8>, Record<Entry>>);

impl Changelog {
    /// Folds `record` in, unless the key's held entry is as new.
    pub fn insert(&mut self, record: Record<Entry>) {
        let held = self.0.get(&record.payload.key);
        if held.is_none_or(|held| held.offset < record.offset) {
            self.0.insert(record.payload.key.clone(), record);
        }
    }

    /// Returns the newest entry of `key`, unless it deletes the key.
    #[must_use]
    pub fn get(&self, key: &[u8]) -> Option<&Record<Entry>> {
        self.0
            .get(key)
            .filter(|record| record.payload.value.is_some())
    }

    /// Returns the offset of the newest entry folded in.
    #[must_use]
    pub fn newest(&self) -> Option<Offset> {
        self.0.values().map(|record| record.offset).max()
    }

    /// Returns each blob a key's newest entry names, with that entry's author, the host that
    /// produced it: the blobs the locket keeps for the topic.
    pub fn blobs(&self) -> impl Iterator<Item = (Hash, EndpointId)> + '_ {
        let values = self.0.values();
        let live = values.filter(|record| record.payload.value.is_some());
        live.flat_map(|record| {
            let blobs = record.payload.blobs.iter();
            blobs.map(|blob| (*blob, record.author))
        })
    }
}

/// The `position` topic folded: each app's newest position on each input, and every topic its
/// commits wrote.
#[derive(Debug, Clone, Default)]
pub struct Positions(BTreeMap<Name, Held>);

/// One app's newest handled offset of each input, and its topics.
#[derive(Debug, Clone, Default)]
struct Held {
    handled: BTreeMap<String, Offset>,
    topics: BTreeSet<String>,
}

impl Positions {
    /// Folds `record` in: the app's handled offset of its input moves forward, and its topics
    /// gain the record's.
    pub fn insert(&mut self, record: Record<Position>) {
        let Position {
            app,
            input,
            handled,
            topics,
        } = record.payload;
        let held = self.0.entry(app).or_default();
        let offset = held.handled.entry(input).or_insert(handled);
        *offset = (*offset).max(handled);
        held.topics.extend(topics);
    }

    /// Returns the offset of the newest record of `input` that `app` has handled, or none before
    /// its first.
    #[must_use]
    pub fn handled(&self, app: &Name, input: &str) -> Option<Offset> {
        self.0.get(app)?.handled.get(input).copied()
    }

    /// Returns `app`'s topics.
    pub fn topics_of(&self, app: &Name) -> impl Iterator<Item = &str> {
        let topics = self
            .0
            .get(app)
            .into_iter()
            .flat_map(|held| held.topics.iter());
        topics.map(String::as_str)
    }

    /// Returns every app's topics.
    pub fn topics(&self) -> impl Iterator<Item = &str> {
        let topics = self.0.values().flat_map(|held| held.topics.iter());
        topics.map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns the record of `entry` at `offset`, by the key of 2.
    fn at<T>(offset: u64, payload: T) -> Record<T> {
        Record {
            offset: Offset::from(offset),
            time: jiff::Timestamp::UNIX_EPOCH,
            author: identity::SecretKey::from_bytes(&[2; 32]).public(),
            payload,
        }
    }

    /// Returns the entry of `key` holding `value` and naming `blobs`.
    fn entry(key: &str, value: Option<&str>, blobs: &[u8]) -> Entry {
        Entry {
            key: key.as_bytes().to_vec(),
            value: value.map(|value| value.as_bytes().to_vec()),
            blobs: blobs
                .iter()
                .map(|byte| Hash::from_bytes([*byte; 32]))
                .collect(),
        }
    }

    // A key's newest entry is its value and names the blobs kept: a superseded entry's blob is
    // no longer kept, a deleted key holds no value and keeps none, and an entry delivered again
    // or out of date changes nothing.
    #[test]
    fn changelog_holds_each_keys_newest_entry() {
        let mut changelog = Changelog::default();
        changelog.insert(at(1, entry("page", Some("one"), &[1])));
        changelog.insert(at(2, entry("logo", Some("png"), &[2])));
        changelog.insert(at(3, entry("page", Some("two"), &[3])));
        changelog.insert(at(1, entry("page", Some("one"), &[1])));
        let value = changelog
            .get(b"page")
            .map(|record| record.payload.value.clone());
        assert_eq!(value, Some(Some(b"two".to_vec())));
        let kept: BTreeSet<Hash> = changelog.blobs().map(|(blob, _)| blob).collect();
        assert_eq!(kept, [2, 3].map(|byte| Hash::from_bytes([byte; 32])).into());

        changelog.insert(at(4, entry("logo", None, &[])));
        assert!(changelog.get(b"logo").is_none());
        let kept: BTreeSet<Hash> = changelog.blobs().map(|(blob, _)| blob).collect();
        assert_eq!(kept, [Hash::from_bytes([3; 32])].into());
        assert_eq!(changelog.newest(), Some(Offset::from(4)));
    }

    // A host's newest load is its own: an older record delivered late changes nothing, and
    // another host's is apart.
    #[test]
    fn loads_hold_each_hosts_newest() {
        let locket =
            identity::Seed::<identity::Root>::generate().child(&"dev".parse().expect("a name"));
        let [host, other] =
            ["dev-3", "dev-5"].map(|name| locket.child(&name.parse().expect("a name")).id());
        let by = |host: Id<Host>, offset, load: Load| Record {
            author: EndpointId::from(host),
            ..at(offset, load)
        };
        let failed = Load {
            failed: BTreeMap::from([("site".parse().expect("a name"), "no component".to_owned())]),
        };
        let mut loads = Loads::default();
        loads.insert(by(host, 3, failed.clone()));
        loads.insert(by(host, 7, Load::default()));
        loads.insert(by(host, 3, failed.clone()));
        loads.insert(by(other, 5, failed.clone()));
        assert_eq!(loads.of(host), Some(&Load::default()));
        assert_eq!(loads.of(other), Some(&failed));
    }

    // An app's handled offset of each input only moves forward, and its topics are every topic
    // its commits wrote.
    #[test]
    fn positions_hold_each_inputs_newest_offset_and_every_topic() {
        let app: Name = "site".parse().expect("a name");
        let position = |input: &str, handled, topics: &[&str]| Position {
            app: app.clone(),
            input: input.to_owned(),
            handled: Offset::from(handled),
            topics: topics.iter().map(|name| topic(&app, name)).collect(),
        };
        let mut positions = Positions::default();
        positions.insert(at(5, position("feed/a", 4, &["pages"])));
        positions.insert(at(9, position("feed/a", 8, &["visits"])));
        positions.insert(at(10, position("feed/b", 3, &[])));
        positions.insert(at(5, position("feed/a", 4, &["pages"])));
        assert_eq!(positions.handled(&app, "feed/a"), Some(Offset::from(8)));
        assert_eq!(positions.handled(&app, "feed/b"), Some(Offset::from(3)));
        assert_eq!(positions.handled(&app, "feed/c"), None);
        assert_eq!(positions.topics_of(&app).count(), 2);
        let topics: Vec<&str> = positions.topics().collect();
        assert_eq!(topics, ["site/pages", "site/visits"]);
        assert!(topics.iter().all(|topic| is_app_topic(topic)));
        assert!(!is_app_topic(Position::TOPIC));
    }
}
