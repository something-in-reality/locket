//! [`Topology`]: the cluster's hosts and the [`Roles`] they hold, as a `Declaration` carries them,
//! and what the roles decide: the hosts of the cluster, the providers of blobs, and the writers
//! of each topic.

use std::collections::{BTreeMap, BTreeSet};

use identity::{EndpointId, Host, Id, Name};
use log::Payload as _;
use serde::{Deserialize, Serialize};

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
    /// `builder`, the builders in order.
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

/// The cluster's topology: each host's name and id, and the hosts of each role. Every host a role
/// names is one of its hosts.
///
/// [`Topology::new`] and serde parse it; the fields are read through its accessors. What the
/// roles decide is [`Topology::name`], [`Topology::providers`] and [`Topology::writes`].
///
/// # Examples
///
/// ```
/// use std::collections::{BTreeMap, BTreeSet};
///
/// use identity::EndpointId;
/// use log::Payload as _;
/// use protocol::{Deploy, Roles, Topology};
///
/// let server = "6a35dfdf21c63fe1292e01d2ac3ddc9174b6f7a456bead63d2c4f848189c6d4b".parse()?;
/// let roles = Roles::new("server".parse()?, vec!["server".parse()?], vec!["server".parse()?])?;
/// let hosts = BTreeMap::from([("server".parse()?, server)]);
/// let topology = Topology::new(hosts, roles)?;
///
/// let endpoint = EndpointId::from(server);
/// assert_eq!(topology.name(&endpoint).map(|name| name.as_str()), Some("server"));
/// assert!(topology.writes(&endpoint, Deploy::TOPIC));
/// assert_eq!(topology.providers(), BTreeSet::from([server]));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Fields")]
pub struct Topology {
    hosts: BTreeMap<Name, Id<Host>>,
    roles: Roles,
}

/// A topology's fields before they parse.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fields {
    hosts: BTreeMap<Name, Id<Host>>,
    roles: Roles,
}

impl TryFrom<Fields> for Topology {
    type Error = Error;

    fn try_from(fields: Fields) -> Result<Self> {
        Topology::new(fields.hosts, fields.roles)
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

    /// Returns the name of the host whose endpoint is `endpoint`, when it is one of the
    /// topology's hosts.
    #[must_use]
    pub fn name(&self, endpoint: &EndpointId) -> Option<&Name> {
        self.hosts
            .iter()
            .find(|(_, id)| EndpointId::from(**id) == *endpoint)
            .map(|(name, _)| name)
    }

    /// Returns the providers of blobs: the object hosts and the builders.
    #[must_use]
    pub fn providers(&self) -> BTreeSet<Id<Host>> {
        self.ids(Role::Object)
            .chain(self.ids(Role::Builder))
            .collect()
    }

    /// Returns whether `endpoint` writes `topic` as one of the topology's hosts: `deploy` written
    /// by the builders, and `status` and `diagnostic` by every host. Public for `tests/replay.rs`,
    /// which holds each decision to its recorded answer.
    #[must_use]
    pub fn writes(&self, endpoint: &EndpointId, topic: &str) -> bool {
        let Some(name) = self.name(endpoint) else {
            return false;
        };
        match topic {
            Deploy::TOPIC => self.roles.held(name).any(|role| role == Role::Builder),
            Status::TOPIC | Diagnostic::TOPIC => true,
            _ => false,
        }
    }

    /// Returns the id of each host that holds `role`.
    fn ids(&self, role: Role) -> impl Iterator<Item = Id<Host>> + '_ {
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
