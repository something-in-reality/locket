//! The owner's files, in the few words that the tests need.

use std::collections::{BTreeMap, BTreeSet};

/// The Mac that the owner sits at.
pub(crate) const LAPTOP: &str = "laptop";

/// The Linux machine that builds.
pub(crate) const VM: &str = "vm";

/// The machine in the cloud, with the database, facing the internet.
pub(crate) const CLOUD: &str = "cloud";

/// A machine that comes and goes: a guest of the laptop, or another in the cloud.
pub(crate) const SPARE: &str = "spare";

/// Each host that the files may declare.
pub(crate) const HOSTS: [&str; 4] = [LAPTOP, VM, CLOUD, SPARE];

/// The owner's user, on every host.
pub(crate) const ALICE: &str = "alice";

/// The other user, who comes and goes.
pub(crate) const BOB: &str = "bob";

/// An app that tries to reach what no app may.
pub(crate) const INTRUDER: &str = "intruder";

/// The same code as an app whose world does not say all that it imports. Its revision says which of
/// [`UNSAID`] is left out.
pub(crate) const SMUGGLER: &str = "smuggler";

/// What the worlds of [`SMUGGLER`]'s revisions leave out: of a package, all, and one interface of two.
pub(crate) const UNSAID: [&str; 2] = ["wasi:http/client", "wasi:sockets/ip-name-lookup"];

/// The zone in which every hostname is.
pub(crate) const ZONE: &str = "example.org";

/// The hostname of the locket's relay, which issues the tokens of the locket's components.
pub(crate) const RELAY: &str = "relay.example.org";

/// What the files say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Files {
    /// Each host, by name.
    pub(crate) hosts: BTreeMap<String, Host>,
    /// Each app, by name.
    pub(crate) apps: BTreeMap<String, App>,
    /// The text of the text record of each hostname that `cloud`'s modules declare.
    pub(crate) records: BTreeMap<String, String>,
    /// What hosts' modules serve, by hostname and public port.
    pub(crate) ports: BTreeMap<(String, u16), Port>,
    /// Bob's secret, which each of their hosts reads.
    pub(crate) secret: Option<String>,
    /// Whether `cloud` has a bucket for its backups.
    pub(crate) backups: bool,
    /// Whether `spare` is in the cloud.
    pub(crate) abroad: bool,
}

/// A host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Host {
    /// The revision of its configuration. Every fourth has another Linux kernel, to which the
    /// host restarts, and every hundredth is of another release of locket.
    pub(crate) revision: u32,
    /// Its users.
    pub(crate) users: BTreeSet<String>,
}

/// An app, which keeps notes in a topic of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct App {
    /// The revision of its code.
    pub(crate) revision: u32,
    /// The host that it runs on.
    pub(crate) host: String,
}

/// Where a public port of a hostname leads: to a port of a host's loopback address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Port {
    /// The host.
    pub(crate) host: String,
    /// The port there.
    pub(crate) to: u16,
    /// Where TLS ends: `terminate`, `passthrough` or `raw`.
    pub(crate) tls: String,
    /// Whether a PROXY header with the client's address comes first.
    pub(crate) proxy: bool,
}

impl App {
    /// Returns the hostname at which the app `name` answers.
    pub(crate) fn hostname(name: &str) -> String {
        format!("{name}.{ZONE}")
    }

    /// Returns the topic of the app `name`.
    pub(crate) fn topic(name: &str) -> String {
        format!("{name}.note.v1")
    }
}

impl Files {
    /// Returns the files of a new locket: `laptop`, `vm` and `cloud`, with both users on
    /// each, and the app `notes` on `cloud`.
    pub(crate) fn new() -> Files {
        let host = |name: &str| (name.to_owned(), Host::new());
        let notes = App {
            revision: 1,
            host: CLOUD.to_owned(),
        };
        Files {
            hosts: BTreeMap::from([LAPTOP, VM, CLOUD].map(host)),
            apps: BTreeMap::from([("notes".to_owned(), notes)]),
            records: BTreeMap::new(),
            ports: BTreeMap::new(),
            secret: None,
            backups: false,
            abroad: false,
        }
    }

    /// Returns the host `name`, to edit it.
    ///
    /// # Panics
    ///
    /// Panics if the files have no such host.
    pub(crate) fn host(&mut self, name: &str) -> &mut Host {
        self.hosts.get_mut(name).expect("the files have the host")
    }
}

impl Host {
    /// Returns a new host, with both users.
    pub(crate) fn new() -> Host {
        Host {
            revision: 1,
            users: BTreeSet::from([ALICE, BOB].map(str::to_owned)),
        }
    }
}
