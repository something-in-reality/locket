//! [`Topology`]: the cluster's hosts, the [`Roles`] they hold and the writers of each [`Topic`]
//! beyond belmont's own records, as a `Declaration` carries them, and what they decide: the hosts
//! of the cluster, the providers of blobs, and the writers of each topic.

use std::borrow::Borrow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use identity::{EndpointId, Host, Id, Name};
use log::Payload as _;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::admission::SIGNED;

use crate::deploy::Deploy;
use crate::diagnostic::Diagnostic;
use crate::error::{Error, Result};
use crate::status::Status;

/// A responsibility a cluster declares once, in `cluster.toml`'s `[roles]`, spelled in
/// lowercase.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, strum::Display,
)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum Role {
    /// The log, the one totally ordered store of records.
    Log,
    /// The blob store that holds closures durably.
    Object,
    /// The builder, which builds the systems the declaration assigns it.
    Builder,
}

/// The hosts of each role, by name, as `cluster.toml`'s `[roles]` declares them: one host holds
/// the log, the object hosts are a set and the builders an ordered list, each host named once.
///
/// [`Roles::new`] holds each list to naming each host once, and serde reads `log` as a string and
/// each other role as a list through it.
///
/// # Examples
///
/// ```
/// use protocol::Roles;
///
/// let roles: Roles = toml::from_str("log = \"a\"\nbuilder = [\"b\", \"a\"]")?;
/// assert_eq!(roles.builder().len(), 2);
/// assert!(toml::from_str::<Roles>("log = \"a\"\nbuilder = [\"b\", \"b\"]").is_err());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Declared")]
pub struct Roles {
    log: Name,
    object: BTreeSet<Name>,
    builder: Vec<Name>,
}

/// `[roles]` as written, before each list is held to naming each host once.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Declared {
    log: Name,
    #[serde(default)]
    object: Vec<Name>,
    #[serde(default)]
    builder: Vec<Name>,
}

impl TryFrom<Declared> for Roles {
    type Error = Error;

    fn try_from(declared: Declared) -> Result<Self> {
        Roles::new(declared.log, declared.object, declared.builder)
    }
}

impl Roles {
    /// Returns the roles of `log`, the host that holds the log, `object`, the object hosts, and
    /// `builder`, the builders in order. Public as the one constructor, which serde reads
    /// through and the tests of the crates above call.
    ///
    /// # Errors
    ///
    /// [`Error::Twice`] when `object` or `builder` names a host twice.
    pub fn new(log: Name, object: Vec<Name>, builder: Vec<Name>) -> Result<Self> {
        for (role, hosts) in [(Role::Object, &object), (Role::Builder, &builder)] {
            let mut seen = BTreeSet::new();
            if let Some(twice) = hosts.iter().find(|host| !seen.insert(*host)) {
                return Err(Error::Twice {
                    role,
                    found: twice.clone(),
                });
            }
        }
        Ok(Roles {
            log,
            object: object.into_iter().collect(),
            builder,
        })
    }

    /// Returns the host that holds the log.
    #[must_use]
    pub fn log(&self) -> &Name {
        &self.log
    }

    /// Returns the object hosts.
    #[must_use]
    pub fn object(&self) -> &BTreeSet<Name> {
        &self.object
    }

    /// Returns the builders, in declared order.
    #[must_use]
    pub fn builder(&self) -> &[Name] {
        &self.builder
    }

    /// Returns each role with each host that holds it: the log, then the object hosts, then the
    /// builders.
    pub fn iter(&self) -> impl Iterator<Item = (Role, &Name)> {
        let log = std::iter::once((Role::Log, &self.log));
        let object = self.object.iter().map(|host| (Role::Object, host));
        let builder = self.builder.iter().map(|host| (Role::Builder, host));
        log.chain(object).chain(builder)
    }

    /// Returns each role `host` holds.
    pub fn held<'a>(&'a self, host: &'a Name) -> impl Iterator<Item = Role> + 'a {
        let held = self.iter().filter(move |(_, name)| *name == host);
        held.map(|(role, _)| role)
    }
}

/// The writers of the topic of one of belmont's own records.
enum Own {
    /// A `belmont` process the cluster's key signed.
    Signed,
    /// The hosts that hold a role.
    Role(Role),
    /// Every host.
    Hosts,
}

impl Own {
    /// Returns the writers of `topic` when it is the topic of one of belmont's own records, each
    /// named by its record's `TOPIC` or by [`SIGNED`]: the one statement of which topics are
    /// belmont's own.
    fn of(topic: &str) -> Option<Own> {
        match topic {
            Deploy::TOPIC => Some(Own::Role(Role::Builder)),
            Status::TOPIC | Diagnostic::TOPIC => Some(Own::Hosts),
            topic => SIGNED.contains(&topic).then_some(Own::Signed),
        }
    }
}

/// The name of a topic beyond belmont's own records, whose writers a [`Topology`] states: 1 to
/// [`log::MAX_TOPIC`] bytes, each a character the log's store names a keyspace in, which are
/// ASCII letters and digits, `_`, `-`, `.`, `#` and `$`, and none of `declaration`, `provision`,
/// `deploy`, `status` and `diagnostic`, whose writers the roles and the cluster's key decide.
///
/// # Examples
///
/// ```
/// use protocol::Topic;
///
/// assert_eq!("notes".parse::<Topic>()?.to_string(), "notes");
/// assert!("deploy".parse::<Topic>().is_err());
/// assert!("notes/2026".parse::<Topic>().is_err());
/// # Ok::<(), protocol::Error>(())
/// ```
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct Topic(String);

impl FromStr for Topic {
    type Err = Error;

    /// Parses a topic's name.
    ///
    /// # Errors
    ///
    /// [`Error::Topic`] for an empty name, one longer than [`log::MAX_TOPIC`] bytes, one that
    /// holds a character outside those of a keyspace's name, and the topic of one of belmont's
    /// own records.
    fn from_str(text: &str) -> Result<Self> {
        let named = |byte: &u8| byte.is_ascii_alphanumeric() || b"_-.#$".contains(byte);
        let bounded = (1..=log::MAX_TOPIC).contains(&text.len()) && text.bytes().all(|b| named(&b));
        if !bounded || Own::of(text).is_some() {
            return Err(Error::Topic {
                found: text.to_owned(),
            });
        }
        Ok(Topic(text.to_owned()))
    }
}

impl fmt::Display for Topic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Borrow<str> for Topic {
    fn borrow(&self) -> &str {
        &self.0
    }
}

/// The cluster's topology: each host's name and id, the hosts of each role, and the hosts that
/// write each topic beyond belmont's own records. Every host a role or a topic names is one of
/// its hosts.
///
/// The topology is where a host's name, its id and its endpoint meet: every record and every
/// decision names a host by its id, a name is read here, for a person, and an endpoint's id
/// becomes a host's here alone ([`Topology::host`]). [`Topology::new`] and serde parse it; the
/// fields are read through its accessors. What the roles decide is [`Topology::providers`] and,
/// through a host's [`Admission`](crate::admission::Admission), who writes each topic.
///
/// # Examples
///
/// ```
/// use std::collections::{BTreeMap, BTreeSet};
///
/// use protocol::{Roles, Topology};
///
/// let server = "6a35dfdf21c63fe1292e01d2ac3ddc9174b6f7a456bead63d2c4f848189c6d4b".parse()?;
/// let roles = Roles::new("server".parse()?, vec!["server".parse()?], vec!["server".parse()?])?;
/// let hosts = BTreeMap::from([("server".parse()?, server)]);
/// let topics = BTreeMap::from([("notes".parse()?, BTreeSet::from(["server".parse()?]))]);
/// let topology = Topology::new(hosts, roles, topics)?;
///
/// assert_eq!(topology.name(server).map(|name| name.as_str()), Some("server"));
/// assert_eq!(topology.host(&server.into()), Some(server));
/// assert_eq!(topology.providers(), BTreeSet::from([server]));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Fields")]
pub struct Topology {
    hosts: BTreeMap<Name, Id<Host>>,
    roles: Roles,
    topics: BTreeMap<Topic, BTreeSet<Name>>,
}

/// A topology's fields before they parse.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fields {
    hosts: BTreeMap<Name, Id<Host>>,
    roles: Roles,
    #[serde(default)]
    topics: BTreeMap<Topic, BTreeSet<Name>>,
}

impl TryFrom<Fields> for Topology {
    type Error = Error;

    fn try_from(fields: Fields) -> Result<Self> {
        Topology::new(fields.hosts, fields.roles, fields.topics)
    }
}

impl Topology {
    /// Returns the topology of `hosts`, `roles` and `topics`, the hosts that write each topic
    /// beyond belmont's own records.
    ///
    /// # Errors
    ///
    /// [`Error::Host`] when a role names a host outside `hosts`, and [`Error::Writer`] when a
    /// topic does.
    pub fn new(
        hosts: BTreeMap<Name, Id<Host>>,
        roles: Roles,
        topics: BTreeMap<Topic, BTreeSet<Name>>,
    ) -> Result<Self> {
        if let Some((role, found)) = roles.iter().find(|(_, name)| !hosts.contains_key(*name)) {
            return Err(Error::Host {
                role,
                found: found.clone(),
            });
        }
        let mut writers = topics
            .iter()
            .flat_map(|(topic, names)| names.iter().map(move |name| (topic, name)));
        if let Some((topic, found)) = writers.find(|(_, name)| !hosts.contains_key(*name)) {
            return Err(Error::Writer {
                topic: topic.clone(),
                found: found.clone(),
            });
        }
        Ok(Topology {
            hosts,
            roles,
            topics,
        })
    }

    /// Returns each host's id, by name.
    #[must_use]
    pub fn hosts(&self) -> &BTreeMap<Name, Id<Host>> {
        &self.hosts
    }

    /// Returns the hosts of each role.
    #[must_use]
    pub fn roles(&self) -> &Roles {
        &self.roles
    }

    /// Returns the host whose endpoint is `endpoint`, when it is one of the topology's hosts: the
    /// one place an endpoint's id becomes a host's.
    #[must_use]
    pub fn host(&self, endpoint: &EndpointId) -> Option<Id<Host>> {
        let mut hosts = self.hosts.values().copied();
        hosts.find(|host| EndpointId::from(*host) == *endpoint)
    }

    /// Returns the name of `host`, when it is one of the topology's hosts.
    #[must_use]
    pub fn name(&self, host: Id<Host>) -> Option<&Name> {
        let named = self.hosts.iter().find(|(_, id)| **id == host);
        named.map(|(name, _)| name)
    }

    /// Returns the providers of blobs: the object hosts and the builders.
    #[must_use]
    pub fn providers(&self) -> BTreeSet<Id<Host>> {
        self.ids(Role::Object)
            .chain(self.ids(Role::Builder))
            .collect()
    }

    /// Returns whether `host` writes `topic` as one of the topology's hosts: `deploy` written by
    /// the builders, `status` and `diagnostic` by every host, and any other topic by the hosts
    /// the topology states for it, or by none.
    #[must_use]
    pub(crate) fn writes(&self, host: Id<Host>, topic: &str) -> bool {
        let Some(name) = self.name(host) else {
            return false;
        };
        match Own::of(topic) {
            Some(Own::Signed) => false,
            Some(Own::Role(role)) => self.holds(host, role),
            Some(Own::Hosts) => true,
            None => self
                .topics
                .get(topic)
                .is_some_and(|hosts| hosts.contains(name)),
        }
    }

    /// Returns whether `host` is one of the topology's hosts and holds `role`.
    #[must_use]
    pub(crate) fn holds(&self, host: Id<Host>, role: Role) -> bool {
        self.ids(role).any(|held| held == host)
    }

    /// Returns the id of each host that holds `role`.
    pub(crate) fn ids(&self, role: Role) -> impl Iterator<Item = Id<Host>> + '_ {
        self.roles
            .iter()
            .filter(move |(held, _)| *held == role)
            .map(|(_, name)| self.hosts[name])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVER: &str = "6a35dfdf21c63fe1292e01d2ac3ddc9174b6f7a456bead63d2c4f848189c6d4b";

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    // A role naming a host outside the topology's hosts is refused, as built and as read through
    // serde, and the refusal names the role.
    #[test]
    fn role_naming_an_unknown_host_is_refused() {
        let hosts = BTreeMap::from([(name("server"), SERVER.parse().expect("an id"))]);
        let builder = Roles::new(name("server"), vec![], vec![name("server"), name("dev")])
            .expect("the roles");
        let refusal =
            Topology::new(hosts.clone(), builder, BTreeMap::new()).expect_err("an unknown builder");
        assert!(
            matches!(&refusal, Error::Host { role: Role::Builder, found } if found.as_str() == "dev"),
            "{refusal}"
        );
        let object = Roles::new(name("server"), vec![name("dev")], vec![]).expect("the roles");
        let refusal =
            Topology::new(hosts, object, BTreeMap::new()).expect_err("an unknown object host");
        assert_eq!(
            refusal.to_string(),
            "expected role `object` to name a host of the topology, found `dev`"
        );

        let text = format!(
            "hosts = {{ server = \"{SERVER}\" }}\n\
             roles = {{ log = \"dev\", object = [], builder = [] }}\n"
        );
        let refusal = toml::from_str::<Topology>(&text).expect_err("an unknown log host");
        assert!(refusal.to_string().contains("role `log`"), "{refusal}");
    }

    // A topic is 1 to the log's longest topic in bytes, each a character fjall documents for a
    // keyspace's name, and none of belmont's own records', so no topology states the writers of
    // `deploy` or a topic the log's store has no name for.
    #[test]
    fn topic_is_a_keyspace_name_within_the_logs_bound_and_none_of_belmonts_own() {
        let longest = "m".repeat(log::MAX_TOPIC);
        for text in ["notes", "Home.user_1-a#b$c", longest.as_str()] {
            assert_eq!(text.parse::<Topic>().expect(text).to_string(), text);
        }
        let longer = "m".repeat(log::MAX_TOPIC + 1);
        let own = ["declaration", "provision", "deploy", "status", "diagnostic"];
        let unnamed = ["home/user", "a b", "n\u{f6}tes", "a\nb", "a:b", "*"];
        for text in own.into_iter().chain(unnamed).chain(["", longer.as_str()]) {
            let refusal = text.parse::<Topic>().expect_err(text);
            assert!(
                matches!(&refusal, Error::Topic { found } if found == text),
                "{refusal}"
            );
        }
        let stated = "hosts = {}\nroles = { log = \"a\" }\ntopics = { deploy = [] }\n";
        let refusal = toml::from_str::<Topology>(stated).expect_err("writers of `deploy`");
        assert!(refusal.to_string().contains("found `deploy`"), "{refusal}");
    }

    // A topic whose writers name a host outside the topology's hosts is refused, as built and as
    // read through serde, and the refusal names the topic.
    #[test]
    fn topic_naming_an_unknown_host_is_refused() {
        let hosts = BTreeMap::from([(name("server"), SERVER.parse().expect("an id"))]);
        let roles = Roles::new(name("server"), vec![], vec![]).expect("the roles");
        let topic: Topic = "notes".parse().expect("a topic");
        let writers = BTreeSet::from([name("server"), name("dev")]);
        let refusal = Topology::new(hosts, roles, BTreeMap::from([(topic, writers)]));
        assert_eq!(
            refusal.expect_err("an unknown writer").to_string(),
            "expected a writer of `notes` to be a host of the topology, found `dev`"
        );
        let text = format!(
            "hosts = {{ server = \"{SERVER}\" }}\n\
             roles = {{ log = \"server\" }}\n\
             topics = {{ notes = [\"dev\"] }}\n"
        );
        let refusal = toml::from_str::<Topology>(&text).expect_err("an unknown writer");
        assert!(
            refusal.to_string().contains("a writer of `notes`"),
            "{refusal}"
        );
    }

    // `Roles::new` refuses a list that names a host twice, as serde does.
    #[test]
    fn roles_name_each_host_once() {
        for (object, builder, role) in [
            (vec![name("a"), name("a")], vec![], Role::Object),
            (vec![], vec![name("a"), name("b"), name("a")], Role::Builder),
        ] {
            let refusal = Roles::new(name("a"), object, builder).expect_err("a host named twice");
            assert!(
                matches!(&refusal, Error::Twice { role: refused, found } if *refused == role && found.as_str() == "a"),
                "{refusal}"
            );
        }
    }

    // `[roles]` reads `log` as a string and the others as lists, each naming a host once.
    #[test]
    fn roles_hold_to_their_cardinality() {
        let roles: Roles =
            toml::from_str("log = \"a\"\nobject = [\"a\", \"b\"]\nbuilder = [\"b\"]")
                .expect("the roles");
        let held: Vec<_> = roles
            .iter()
            .map(|(role, name)| (role, name.as_str()))
            .collect();
        assert_eq!(
            held,
            [
                (Role::Log, "a"),
                (Role::Object, "a"),
                (Role::Object, "b"),
                (Role::Builder, "b")
            ]
        );
        for (text, named) in [
            (
                "log = [\"a\", \"b\"]",
                "invalid type: sequence, expected a string",
            ),
            ("object = [\"a\"]", "missing field `log`"),
            (
                "log = \"a\"\nbuilder = [\"b\", \"b\"]",
                "expected role `builder` to name each host once, found `b` twice",
            ),
            (
                "log = \"a\"\nobject = [\"b\", \"b\"]",
                "expected role `object` to name each host once, found `b` twice",
            ),
            ("log = \"a\"\nstore = [\"a\"]", "unknown field `store`"),
        ] {
            let refusal = toml::from_str::<Roles>(text).expect_err(text);
            assert!(refusal.to_string().contains(named), "{text}: {refusal}");
        }
    }
}
