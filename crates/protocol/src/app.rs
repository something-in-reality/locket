//! An app's records: [`Entry`], a record of one of the app's topics, and [`Position`], its
//! acknowledgement of a record of one of its inputs; [`Changelog`] and [`Positions`], their
//! folds. [`Load`] is a host's record of the apps it runs, and [`Loads`] its fold.
//!
//! An app is a function from a record of an input to records of its own topics, `<app>/<name>`.
//! A host hands a record to the app and commits the entries it answered with and their
//! [`Position`] in one batch on the app's topic `<app>/position`, conditional on that topic's
//! newest record: of hosts handing one record at once one commits, so each record's entries are
//! committed once. Each topic is read as a Kafka Streams changelog topic: the newest entry of a
//! key is the key's value.

use std::collections::{BTreeMap, BTreeSet};

use identity::{EndpointId, Format, Host, Id, Name};
use iroh_blobs::Hash;
use log::{Offset, Payload, Record};
use serde::{Deserialize, Serialize};

/// The name of an app's topic of acknowledgements, `<app>/position`; no other topic of the app
/// takes it.
pub const POSITION: &str = "position";

/// A record of one of an app's topics: `key`'s value, or none where the entry deletes the key, and
/// every blob the value names.
///
/// The value is the WAVE text of a value of the topic's WIT type, as wasmtime writes it. The host
/// keeps each blob a key's newest entry names, and hands an app only blobs named by the record it
/// hands it; a blob named only inside `value` is neither kept nor readable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// The key, as the app encodes it.
    pub key: Vec<u8>,
    /// The value, or none for a deleted key.
    pub value: Option<String>,
    /// The blobs the value names.
    pub blobs: Vec<Hash>,
}

impl Format for Entry {
    const NAME: &'static str = "an app's entry";
    const VERSION: u32 = 2;
}

/// An app's acknowledgement of the record at `handled` of `input`, committed in the batch of the
/// entries handling it wrote, on the app's topic `<app>/position`.
///
/// `committed` is the input's committed offset as Kafka's consumer commits it: every record of
/// `input` before it is acknowledged, so a fold holds the acknowledgements at or after it alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    /// The input.
    pub input: String,
    /// The offset of the record acknowledged.
    pub handled: Offset,
    /// The offset before which every record of `input` is acknowledged.
    pub committed: Offset,
    /// The app's topics the batch wrote.
    pub topics: BTreeSet<String>,
}

impl Format for Position {
    const NAME: &'static str = "an app's position";
    const VERSION: u32 = 2;
}

/// A host's record of the apps it runs: each one, and each that failed to load, with why. The
/// host is its author, and appends one as its process starts when it differs from its newest, so
/// its newest holds of the apps it runs now.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Load {
    /// Every app the host runs, those that failed to load among them.
    pub apps: BTreeSet<Name>,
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

    /// Returns every app a host's newest `Load` names.
    #[must_use]
    pub fn apps(&self) -> BTreeSet<&Name> {
        let loads = self.0.values();
        loads.flat_map(|record| &record.payload.apps).collect()
    }
}

/// Returns the topic of `app` named `name`: `<app>/<name>`.
#[must_use]
pub fn topic(app: &Name, name: &str) -> String {
    format!("{app}/{name}")
}

/// The WIT package of an app's topics, under the app's name as its namespace: `<app>:topics`.
pub const PACKAGE: &str = "topics";

/// Returns whether `app` is a WIT namespace, which the package of its topics, `<app>:`[`PACKAGE`],
/// needs: each word between `-` starts with a letter.
#[must_use]
pub fn is_namespace(app: &Name) -> bool {
    let mut words = app.as_str().split('-');
    words.all(|word| word.starts_with(|c: char| c.is_ascii_lowercase()))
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

/// An app's topic `<app>/position` folded: each input's committed offset and the records
/// acknowledged at or after it, every topic the app's batches wrote, and the topic's newest
/// record, which a commit is conditional on.
#[derive(Debug, Clone, Default)]
pub struct Positions {
    inputs: BTreeMap<String, Acknowledged>,
    topics: BTreeSet<String>,
    newest: Option<Offset>,
}

/// One input's committed offset and the records acknowledged at or after it.
#[derive(Debug, Clone, Default)]
struct Acknowledged {
    committed: Offset,
    above: BTreeSet<Offset>,
}

impl Positions {
    /// Folds `record` in: its input's committed offset moves forward, its record is acknowledged,
    /// and the app's topics gain the record's.
    pub fn insert(&mut self, record: Record<Position>) {
        let Position {
            input,
            handled,
            committed,
            topics,
        } = record.payload;
        let acknowledged = self.inputs.entry(input).or_default();
        acknowledged.committed = acknowledged.committed.max(committed);
        acknowledged.above.insert(handled);
        let committed = acknowledged.committed;
        acknowledged.above.retain(|offset| *offset >= committed);
        self.topics.extend(topics);
        self.newest = self.newest.max(Some(record.offset));
    }

    /// Returns whether the record at `offset` of `input` is acknowledged.
    #[must_use]
    pub fn is_acknowledged(&self, input: &str, offset: Offset) -> bool {
        self.inputs.get(input).is_some_and(|acknowledged| {
            offset < acknowledged.committed || acknowledged.above.contains(&offset)
        })
    }

    /// Returns the offset before which every record of `input` is acknowledged.
    #[must_use]
    pub fn committed(&self, input: &str) -> Offset {
        let acknowledged = self.inputs.get(input);
        acknowledged.map_or_else(Offset::default, |acknowledged| acknowledged.committed)
    }

    /// Returns the offset of the topic's newest record, none while it is empty.
    #[must_use]
    pub fn newest(&self) -> Option<Offset> {
        self.newest
    }

    /// Returns the app's topics.
    pub fn topics(&self) -> impl Iterator<Item = &str> {
        self.topics.iter().map(String::as_str)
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
            value: value.map(str::to_owned),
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
        changelog.insert(at(1, entry("page", Some("\"one\""), &[1])));
        changelog.insert(at(2, entry("logo", Some("\"png\""), &[2])));
        changelog.insert(at(3, entry("page", Some("\"two\""), &[3])));
        changelog.insert(at(1, entry("page", Some("\"one\""), &[1])));
        let value = changelog
            .get(b"page")
            .map(|record| record.payload.value.clone());
        assert_eq!(value, Some(Some("\"two\"".to_owned())));
        let kept: BTreeSet<Hash> = changelog.blobs().map(|(blob, _)| blob).collect();
        assert_eq!(kept, [2, 3].map(|byte| Hash::from_bytes([byte; 32])).into());

        changelog.insert(at(4, entry("logo", None, &[])));
        assert!(changelog.get(b"logo").is_none());
        let kept: BTreeSet<Hash> = changelog.blobs().map(|(blob, _)| blob).collect();
        assert_eq!(kept, [Hash::from_bytes([3; 32])].into());
    }

    // An app's name is a WIT namespace when each word between `-` starts with a letter.
    #[test]
    fn namespaces_start_each_word_with_a_letter() {
        let namespace = |app: &str| is_namespace(&app.parse().expect("a name"));
        assert!(namespace("site"));
        assert!(namespace("app-template2"));
        assert!(!namespace("dev-3"));
        assert!(!namespace("3d"));
        assert!(!namespace("a--b"));
    }

    // A host's newest load is its own: an older record delivered late changes nothing, and
    // another host's is apart; the apps are every one a host's newest names.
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
        let [site, feed]: [Name; 2] = ["site", "feed"].map(|name| name.parse().expect("a name"));
        let failed = Load {
            apps: BTreeSet::from([site.clone()]),
            failed: BTreeMap::from([(site.clone(), "no component".to_owned())]),
        };
        let running = Load {
            apps: BTreeSet::from([site.clone(), feed.clone()]),
            failed: BTreeMap::new(),
        };
        let mut loads = Loads::default();
        loads.insert(by(host, 3, failed.clone()));
        loads.insert(by(host, 7, Load::default()));
        loads.insert(by(host, 3, failed.clone()));
        loads.insert(by(other, 5, running.clone()));
        assert_eq!(loads.of(host), Some(&Load::default()));
        assert_eq!(loads.of(other), Some(&running));
        assert_eq!(loads.apps(), BTreeSet::from([&feed, &site]));
    }

    // A record is acknowledged once its position is folded, in any order and however often; the
    // committed offset only moves forward and acknowledges every record before it, so the fold
    // keeps only the acknowledgements at or after it.
    #[test]
    fn positions_acknowledge_records_in_any_order() {
        let position = |input: &str, handled, committed, topics: &[&str]| Position {
            input: input.to_owned(),
            handled: Offset::from(handled),
            committed: Offset::from(committed),
            topics: topics.iter().map(|name| (*name).to_owned()).collect(),
        };
        let mut positions = Positions::default();
        assert_eq!(positions.newest(), None);
        positions.insert(at(20, position("feed/a", 9, 4, &["site/pages"])));
        positions.insert(at(21, position("feed/a", 4, 5, &["site/visits"])));
        positions.insert(at(22, position("feed/b", 3, 0, &[])));
        positions.insert(at(20, position("feed/a", 9, 4, &["site/pages"])));
        let acknowledged = |positions: &Positions, input, offset| {
            positions.is_acknowledged(input, Offset::from(offset))
        };
        assert!(acknowledged(&positions, "feed/a", 4));
        assert!(acknowledged(&positions, "feed/a", 9));
        assert!(!acknowledged(&positions, "feed/a", 5));
        assert!(acknowledged(&positions, "feed/b", 3));
        assert!(!acknowledged(&positions, "feed/c", 0));
        assert_eq!(positions.committed("feed/a"), Offset::from(5));
        assert_eq!(positions.newest(), Some(Offset::from(22)));

        positions.insert(at(23, position("feed/a", 5, 10, &[])));
        assert_eq!(positions.committed("feed/a"), Offset::from(10));
        assert!(positions.inputs["feed/a"].above.is_empty());
        assert!(acknowledged(&positions, "feed/a", 9));
        let topics: Vec<&str> = positions.topics().collect();
        assert_eq!(topics, ["site/pages", "site/visits"]);
        assert!(topics.iter().all(|topic| is_app_topic(topic)));
    }
}
