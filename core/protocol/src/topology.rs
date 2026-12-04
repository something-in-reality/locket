//! [`Topology`], the locket's hosts and the [`Roles`] they hold.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use identity::{EndpointId, Host, Id, Name};
use log::Payload as _;
use serde::de::{self, IgnoredAny, MapAccess, Visitor};
use serde::ser::SerializeMap as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::app::{self, Load};
use crate::deploy::Deploy;
use crate::diagnostic::Diagnostic;
use crate::error::{Error, Result};
use crate::job::Run;
use crate::progress::Progress;
use crate::status::Status;

/// A responsibility a locket declares once, in `[roles]`, spelled in lowercase.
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

/// The hosts of each role, by name: the store hosts, the first of which holds the log, and the
/// builders, an ordered list, each naming a host once. Every store host holds the object store
/// and follows the log.
///
/// Its encoding, which a [`Topology`] carries, holds the log's host, the object hosts as a set
/// and the builders as a list, as every released locket reads it; the order of the store hosts
/// after the first is not encoded. A locket's file states the store hosts and the builders, which
/// `declaration` reads through [`Roles::new`].
///
/// # Examples
///
/// ```
/// use protocol::Roles;
///
/// let roles = Roles::new(vec!["b".parse()?, "a".parse()?], vec!["a".parse()?])?;
/// assert_eq!(roles.log().as_str(), "b");
/// assert_eq!(roles.builder().len(), 1);
/// assert!(Roles::new(vec![], vec![]).is_err());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Declared")]
pub struct Roles {
    log: Name,
    object: BTreeSet<Name>,
    builder: Vec<Name>,
}

/// The roles as encoded, before [`Roles::encoded`] checks them.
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
        Roles::encoded(declared.log, declared.object, declared.builder)
    }
}

impl Roles {
    /// Returns the roles of `store`, the store hosts, the first holding the log, and `builder`,
    /// the builders in order.
    ///
    /// # Errors
    ///
    /// [`Error::NoStore`] if `store` is empty, and [`Error::Twice`] if `store` or `builder` names
    /// a host twice.
    pub fn new(store: Vec<Name>, builder: Vec<Name>) -> Result<Self> {
        let log = store.first().ok_or(Error::NoStore)?.clone();
        Roles::encoded(log, store, builder)
    }

    /// Returns the roles as encoded: `log`, the log's host, `object`, the object hosts, and
    /// `builder`, the builders in order. A declaration a released locket wrote may hold a log's
    /// host apart from the object hosts.
    ///
    /// # Errors
    ///
    /// [`Error::Twice`] if `object` or `builder` names a host twice.
    fn encoded(log: Name, object: Vec<Name>, builder: Vec<Name>) -> Result<Self> {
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

    /// Returns the store hosts: the log's host, then each other object host by name.
    pub fn store(&self) -> impl Iterator<Item = &Name> {
        let others = self.object.iter().filter(|host| **host != self.log);
        std::iter::once(&self.log).chain(others)
    }

    /// Returns the builders, in declared order.
    #[must_use]
    pub fn builder(&self) -> &[Name] {
        &self.builder
    }

    /// Returns each role with each host that holds it: the log, the object hosts, the builders.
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

/// The writers of a topic whose records a host authors about itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Writers {
    /// The hosts that hold a role.
    Role(Role),
    /// Every host.
    Hosts,
}

impl Writers {
    /// Returns the writers of `topic` if hosts author it: `deploy` and `run` the builders, `status`,
    /// `diagnostic`, `progress`, `load` and an app's topic every host.
    pub(crate) fn of(topic: &str) -> Option<Writers> {
        match topic {
            Deploy::TOPIC | Run::TOPIC => Some(Writers::Role(Role::Builder)),
            Status::TOPIC | Diagnostic::TOPIC | Progress::TOPIC | Load::TOPIC => {
                Some(Writers::Hosts)
            }
            topic if app::is_app_topic(topic) => Some(Writers::Hosts),
            _ => None,
        }
    }
}

/// The locket's topology: each host's name and id, and the hosts of each role, each one of its
/// hosts.
///
/// Records and decisions name a host by its id; the topology gives its name, for a person, and is
/// the one place an endpoint's id becomes a host's ([`Topology::host`]). The roles decide
/// [`Topology::providers`] and, through a host's [`Admission`](crate::admission::Admission), who
/// writes a host's own records.
///
/// # Examples
///
/// ```
/// use std::collections::{BTreeMap, BTreeSet};
///
/// use protocol::{Roles, Topology};
///
/// let server = "6a35dfdf21c63fe1292e01d2ac3ddc9174b6f7a456bead63d2c4f848189c6d4b".parse()?;
/// let roles = Roles::new(vec!["server".parse()?], vec!["server".parse()?])?;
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

/// The declared topics of a topology's version-1 encoding: always an empty map.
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
    /// [`Error::Host`] if a role names a host outside `hosts`.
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

    /// Refuses `assigned`, each host with the builder a declaration assigns its system, when a
    /// builder this topology, the newest `Declaration`'s, names holds no `builder` role: the
    /// system it runs lacks the role, so nothing builds what it is assigned. A builder new to the
    /// locket boots its own image, which carries the role, or the base image and then a system
    /// with the role from another builder.
    ///
    /// # Errors
    ///
    /// [`Error::Unbuilt`] for the first such builder.
    pub fn building(&self, assigned: &BTreeMap<Name, Name>) -> Result<()> {
        for builder in assigned.values().collect::<BTreeSet<_>>() {
            if !self.hosts.contains_key(builder) || self.roles.builder().contains(builder) {
                continue;
            }
            let built = assigned.iter().filter(|(_, assigned)| *assigned == builder);
            return Err(Error::Unbuilt {
                builder: builder.clone(),
                built: built.map(|(host, _)| host.clone()).collect(),
            });
        }
        Ok(())
    }

    /// Returns the host whose endpoint is `endpoint`, if it is one of the topology's hosts.
    #[must_use]
    pub fn host(&self, endpoint: &EndpointId) -> Option<Id<Host>> {
        let mut hosts = self.hosts.values().copied();
        hosts.find(|host| EndpointId::from(*host) == *endpoint)
    }

    /// Returns the name of `host`, if it is one of the topology's hosts.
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
    use expect_test::expect;

    use super::*;

    const SERVER: &str = "6a35dfdf21c63fe1292e01d2ac3ddc9174b6f7a456bead63d2c4f848189c6d4b";

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    // A role naming a host outside the topology is refused, built or deserialized, naming the
    // role.
    #[test]
    fn role_naming_an_unknown_host_is_refused() {
        let hosts = BTreeMap::from([(name("server"), SERVER.parse().expect("an id"))]);
        let builder =
            Roles::new(vec![name("server")], vec![name("server"), name("dev")]).expect("the roles");
        let refusal = Topology::new(hosts.clone(), builder).expect_err("an unknown builder");
        assert!(
            matches!(&refusal, Error::Host { role: Role::Builder, found } if found.as_str() == "dev"),
            "{refusal}"
        );
        let object = Roles::new(vec![name("server"), name("dev")], vec![]).expect("the roles");
        let refusal = Topology::new(hosts, object).expect_err("an unknown object host");
        assert!(
            matches!(&refusal, Error::Host { role: Role::Object, found } if found.as_str() == "dev"),
            "{refusal}"
        );

        let text = format!(
            "hosts = {{ server = \"{SERVER}\" }}\n\
             roles = {{ log = \"dev\", object = [], builder = [] }}\n"
        );
        toml::from_str::<Topology>(&text).expect_err("an unknown log host");
    }

    // A builder the newest declaration names without the `builder` role runs a system without
    // it, so a declaration that assigns it builds is refused, naming what it would build; a
    // builder that held the role, and one new to the locket, refuse nothing.
    #[test]
    fn a_builder_runs_the_role_before_it_builds() {
        let hosts = BTreeMap::from([
            (name("a"), SERVER.parse().expect("an id")),
            (name("b"), SERVER.parse().expect("an id")),
        ]);
        let topology = |builders: &[&str]| {
            let builders = builders.iter().map(|host| name(host)).collect();
            let roles = Roles::new(vec![name("a")], builders).expect("the roles");
            Topology::new(hosts.clone(), roles).expect("a topology")
        };
        let assigned = |builder: &str| -> BTreeMap<Name, Name> {
            BTreeMap::from([(name("a"), name(builder)), (name("b"), name(builder))])
        };
        let refusal = topology(&["a"])
            .building(&assigned("b"))
            .expect_err("b holds no builder role");
        assert!(
            matches!(&refusal, Error::Unbuilt { builder, .. } if builder.as_str() == "b"),
            "{refusal}"
        );
        expect!["host `b` builds the systems of `a`, `b` but runs no system with the `builder` role, so nothing would build them: deploy first with `b` in `builder` after a builder of its platform that runs the role, which builds `b`'s system with it, then deploy this locket"].assert_eq(&refusal.to_string());
        assert!(topology(&["a", "b"]).building(&assigned("b")).is_ok());
        assert!(topology(&["a"]).building(&assigned("a")).is_ok());
        let new = BTreeMap::from([(name("a"), name("new"))]);
        assert!(topology(&["a"]).building(&new).is_ok());
    }

    // `Roles::new` refuses a list that names a host twice, as serde does, and no store host.
    #[test]
    fn roles_name_each_host_once() {
        for (store, builder, role) in [
            (vec![name("a"), name("a")], vec![], Role::Object),
            (
                vec![name("a")],
                vec![name("a"), name("b"), name("a")],
                Role::Builder,
            ),
        ] {
            let refusal = Roles::new(store, builder).expect_err("a host named twice");
            assert!(
                matches!(&refusal, Error::Twice { role: refused, found } if *refused == role && found.as_str() == "a"),
                "{refusal}"
            );
        }
        let refusal = Roles::new(vec![], vec![name("a")]).expect_err("no store host");
        assert!(matches!(refusal, Error::NoStore), "{refusal}");
    }

    // The store hosts are the log's host, then each other object host by name, whether the
    // roles come from the store's list or from an encoding that holds the log apart.
    #[test]
    fn store_hosts_put_the_log_first() {
        let roles = Roles::new(vec![name("c"), name("b"), name("a")], vec![]).expect("the roles");
        let store: Vec<_> = roles.store().map(Name::as_str).collect();
        assert_eq!(store, ["c", "a", "b"]);
        let apart: Roles = toml::from_str("log = \"l\"\nobject = [\"a\"]").expect("the roles");
        let store: Vec<_> = apart.store().map(Name::as_str).collect();
        assert_eq!(store, ["l", "a"]);
    }

    // The encoding reads `log` as a host and the others as lists, each naming a host once.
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
        let mut rendered = String::new();
        for text in [
            "log = [\"a\", \"b\"]",
            "object = [\"a\"]",
            "log = \"a\"\nbuilder = [\"b\", \"b\"]",
            "log = \"a\"\nobject = [\"b\", \"b\"]",
            "log = \"a\"\nstore = [\"a\"]",
        ] {
            let refusal = toml::from_str::<Roles>(text).expect_err(text);
            rendered.push_str(&format!("{text}\n  {}\n", refusal.message()));
        }
        expect![[r#"
            log = ["a", "b"]
              invalid type: sequence, expected a string
            object = ["a"]
              missing field `log`
            log = "a"
            builder = ["b", "b"]
              duplicate host `b` in role `builder`
            log = "a"
            object = ["b", "b"]
              duplicate host `b` in role `object`
            log = "a"
            store = ["a"]
              unknown field `store`, expected one of `log`, `object`, `builder`
        "#]]
        .assert_eq(&rendered);
    }
}
