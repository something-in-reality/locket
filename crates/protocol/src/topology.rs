//! [`Topology`]: the cluster's hosts and the [`Roles`] they hold, as a `Declaration` carries
//! them, and what they decide: the hosts, of either class, and the providers of blobs.
//! [`Writers`] fixes the writers of the hosts' own records.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use identity::{EndpointId, Host, Id, Name};
use log::Payload as _;
use serde::de::{self, IgnoredAny, MapAccess, Visitor};
use serde::ser::SerializeMap as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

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

/// The writers of the topic of a host's own record, whose author is read as a host: `deploy`, by
/// the builders, and `status` and `diagnostic`, by every host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Writers {
    /// The hosts that hold a role.
    Role(Role),
    /// Every host.
    Hosts,
}

impl Writers {
    /// Returns the writers of `topic` when it is the topic of a host's own record: the one
    /// statement of which topics those are.
    pub(crate) fn of(topic: &str) -> Option<Writers> {
        match topic {
            Deploy::TOPIC => Some(Writers::Role(Role::Builder)),
            Status::TOPIC | Diagnostic::TOPIC => Some(Writers::Hosts),
            _ => None,
        }
    }
}

/// The cluster's topology: each host's name and id, and the hosts of each role. Every host a role
/// names is one of its hosts.
///
/// The topology is where a host's name, its id and its endpoint meet: every record and every
/// decision names a host by its id, a name is read here, for a person, and an endpoint's id
/// becomes a host's here alone ([`Topology::host`]). [`Topology::new`] and serde parse it; the
/// fields are read through its accessors. What the roles decide is [`Topology::providers`] and,
/// through a host's [`Admission`](crate::admission::Admission), who writes a host's own records.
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
/// let topology = Topology::new(hosts, roles)?;
///
/// assert_eq!(topology.name(server).map(|name| name.as_str()), Some("server"));
/// assert_eq!(topology.host(&server.into()), Some(server));
/// assert_eq!(topology.providers(), BTreeSet::from([server]));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Fields", into = "Fields")]
pub struct Topology {
    hosts: BTreeMap<Name, Id<Host>>,
    roles: Roles,
}

/// A topology's fields as it is encoded, before they parse.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fields {
    hosts: BTreeMap<Name, Id<Host>>,
    roles: Roles,
    #[serde(default)]
    topics: Topics,
}

impl TryFrom<Fields> for Topology {
    type Error = Error;

    fn try_from(fields: Fields) -> Result<Self> {
        Topology::new(fields.hosts, fields.roles)
    }
}

impl From<Topology> for Fields {
    fn from(topology: Topology) -> Self {
        Fields {
            hosts: topology.hosts,
            roles: topology.roles,
            topics: Topics,
        }
    }
}

/// The place in a topology's version-1 encoding where it held declared topics, which no belmont
/// ever wrote: an empty map, written as one and read only as one.
#[derive(Debug, Default)]
struct Topics;

impl Serialize for Topics {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_map(Some(0))?.end()
    }
}

impl<'de> Deserialize<'de> for Topics {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(Topics)
    }
}

impl<'de> Visitor<'de> for Topics {
    type Value = Topics;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an empty map of topics")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Topics, A::Error> {
        match map.next_key::<IgnoredAny>()? {
            None => Ok(Topics),
            Some(_) => Err(de::Error::invalid_length(1, &self)),
        }
    }
}

impl Topology {
    /// Returns the topology of `hosts` and `roles`.
    ///
    /// # Errors
    ///
    /// [`Error::Host`] when a role names a host outside `hosts`.
    pub fn new(hosts: BTreeMap<Name, Id<Host>>, roles: Roles) -> Result<Self> {
        if let Some((role, found)) = roles.iter().find(|(_, name)| !hosts.contains_key(*name)) {
            return Err(Error::Host {
                role,
                found: found.clone(),
            });
        }
        Ok(Topology { hosts, roles })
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
        let refusal = Topology::new(hosts.clone(), builder).expect_err("an unknown builder");
        assert!(
            matches!(&refusal, Error::Host { role: Role::Builder, found } if found.as_str() == "dev"),
            "{refusal}"
        );
        let object = Roles::new(name("server"), vec![name("dev")], vec![]).expect("the roles");
        let refusal = Topology::new(hosts, object).expect_err("an unknown object host");
        assert_eq!(refusal.to_string(), "unknown host `dev` in role `object`");

        let text = format!(
            "hosts = {{ server = \"{SERVER}\" }}\n\
             roles = {{ log = \"dev\", object = [], builder = [] }}\n"
        );
        let refusal = toml::from_str::<Topology>(&text).expect_err("an unknown log host");
        assert!(refusal.to_string().contains("role `log`"), "{refusal}");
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
                "duplicate host `b` in role `builder`",
            ),
            (
                "log = \"a\"\nobject = [\"b\", \"b\"]",
                "duplicate host `b` in role `object`",
            ),
            ("log = \"a\"\nstore = [\"a\"]", "unknown field `store`"),
        ] {
            let refusal = toml::from_str::<Roles>(text).expect_err(text);
            assert!(refusal.to_string().contains(named), "{text}: {refusal}");
        }
    }
}
