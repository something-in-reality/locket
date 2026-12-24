//! The owner's files, in the few words that the tests need.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::nix::BUCKET;

pub(crate) use schema::test::names::{CLOUD, LAPTOP, OTHER_USER, USER, VM};

/// A machine that comes and goes: a guest of the laptop, or another in the cloud.
pub(crate) const SPARE: &str = "spare";

/// Each host that the files may declare.
pub(crate) const HOSTS: [&str; 4] = [LAPTOP, VM, CLOUD, SPARE];

/// An app that `locket new app` writes.
pub(crate) const GREETER: &str = "greeter";

/// An app that tries to reach what no app may.
pub(crate) const INTRUDER: &str = "intruder";

/// The same code as an app whose world does not say all that it imports. Its revision says which of
/// [`UNSAID`] is left out.
pub(crate) const SMUGGLER: &str = "smuggler";

/// What the worlds of [`SMUGGLER`]'s revisions leave out: of a package, all, and one interface of two.
pub(crate) const UNSAID: [&str; 2] = ["wasi:http/client", "wasi:sockets/ip-name-lookup"];

/// The zone in which every hostname is.
pub(crate) const ZONE: &str = "example.org";

/// The hostname of a new locket's relay, which issues the tokens of the locket's components.
pub(crate) const RELAY: &str = "relay.example.org";

/// Another hostname for the relay.
pub(crate) const OTHER_RELAY: &str = "derp.example.org";

/// What the files say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Files {
    pub(crate) hosts: BTreeMap<String, Host>,
    pub(crate) apps: BTreeMap<String, App>,
    /// The text of the text record of each hostname that `cloud`'s modules declare.
    pub(crate) records: BTreeMap<String, String>,
    /// What hosts' modules serve, by hostname and public port.
    pub(crate) ports: BTreeMap<(String, u16), Port>,
    /// The other user's secret, which each of their hosts reads.
    pub(crate) secret: Option<String>,
    /// The host of the database.
    pub(crate) database: String,
    /// The address of the locket's storage.
    pub(crate) storage: String,
    /// The hostname of the locket's relay.
    pub(crate) relay: String,
    /// Whether `spare` is in the cloud.
    pub(crate) abroad: bool,
    /// Whether `cloud` is of the larger machine type.
    pub(crate) large: bool,
    /// The accounts of each further provider, by its name, with the settings of each.
    pub(crate) accounts: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Host {
    /// The revision of its configuration. Every fourth has another Linux kernel, to which the
    /// host restarts, and every hundredth is of another release of locket.
    pub(crate) revision: u32,
    pub(crate) users: BTreeSet<String>,
}

/// An app, which keeps notes in a topic of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct App {
    pub(crate) revision: u32,
    pub(crate) hosts: Vec<String>,
}

/// Where a public port of a hostname leads: to a port of a host's loopback address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Port {
    pub(crate) host: String,
    pub(crate) to: u16,
    /// Where TLS ends: `terminate`, `passthrough` or `raw`.
    pub(crate) tls: String,
    /// Whether a PROXY header with the client's address comes first.
    pub(crate) proxy: bool,
}

impl App {
    pub(crate) fn hostname(name: &str) -> String {
        format!("{name}.{ZONE}")
    }

    pub(crate) fn topic(name: &str) -> String {
        format!("{name}.note.v1")
    }
}

/// The files of a new locket: `laptop`, `vm` and `cloud`, with both users on each, and the app `notes`
/// on `cloud`.
impl Default for Files {
    fn default() -> Files {
        let host = |name: &str| (name.to_owned(), Host::default());
        let notes = App {
            revision: 1,
            hosts: vec![CLOUD.to_owned()],
        };
        Files {
            hosts: BTreeMap::from([LAPTOP, VM, CLOUD].map(host)),
            apps: BTreeMap::from([("notes".to_owned(), notes)]),
            records: BTreeMap::new(),
            ports: BTreeMap::new(),
            secret: None,
            database: CLOUD.to_owned(),
            storage: format!("gs://{BUCKET}"),
            relay: RELAY.to_owned(),
            abroad: false,
            large: false,
            accounts: BTreeMap::new(),
        }
    }
}

impl Files {
    pub(crate) fn host(&mut self, name: &str) -> &mut Host {
        self.hosts.get_mut(name).expect("the files have the host")
    }

    /// Returns each app on `host`, by name.
    pub(crate) fn apps_on(&self, host: &str) -> impl Iterator<Item = (&String, &App)> {
        let apps = self.apps.iter();
        apps.filter(move |(_, app)| app.hosts.iter().any(|on| on == host))
    }

    /// Returns the folders of buckets that `host` is to reach: that of its backups, if the storage is a bucket.
    pub(crate) fn folders_of(&self, host: &str) -> Vec<String> {
        let bucket = self.storage.strip_prefix("gs://").into_iter();
        bucket.map(|it| format!("{it}/backup/{host}/")).collect()
    }
}

/// A new host, with both users.
impl Default for Host {
    fn default() -> Host {
        Host {
            revision: 1,
            users: BTreeSet::from([USER, OTHER_USER].map(str::to_owned)),
        }
    }
}
