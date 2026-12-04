//! [`Topology`], the locket's hosts, the [`Roles`] they hold, and its units.

use std::collections::{BTreeMap, BTreeSet};

use identity::{EndpointId, Host, Id, Name};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::grant::Unit;

/// A responsibility of the core a locket declares in `[roles]`, spelled in lowercase.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, strum::Display,
)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum Role {
    /// A store host, which holds the object store and follows the log; the first holds the log.
    Store,
    /// A builder, which builds the systems the declaration assigns it.
    Builder,
}

/// The hosts of each role, by name: the store hosts, the first of which holds the log, and the
/// builders, each list naming a host once.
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
#[serde(try_from = "Declared", deny_unknown_fields)]
pub struct Roles {
    store: Vec<Name>,
    builder: Vec<Name>,
}

/// The roles as encoded, before [`Roles::new`] checks them.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Declared {
    store: Vec<Name>,
    #[serde(default)]
    builder: Vec<Name>,
}

impl TryFrom<Declared> for Roles {
    type Error = Error;

    fn try_from(declared: Declared) -> Result<Self> {
        Roles::new(declared.store, declared.builder)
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
        if store.is_empty() {
            return Err(Error::NoStore);
        }
        for (role, hosts) in [(Role::Store, &store), (Role::Builder, &builder)] {
            let mut seen = BTreeSet::new();
            if let Some(twice) = hosts.iter().find(|host| !seen.insert(*host)) {
                let found = twice.clone();
                return Err(Error::Twice { role, found });
            }
        }
        Ok(Roles { store, builder })
    }

    /// Returns the host that holds the log, the first store host.
    #[must_use]
    pub fn log(&self) -> &Name {
        &self.store[0]
    }

    /// Returns the store hosts, the log's first.
    #[must_use]
    pub fn store(&self) -> &[Name] {
        &self.store
    }

    /// Returns the builders, in declared order.
    #[must_use]
    pub fn builder(&self) -> &[Name] {
        &self.builder
    }

    /// Returns each role with each host that holds it.
    pub fn iter(&self) -> impl Iterator<Item = (Role, &Name)> {
        let store = self.store.iter().map(|host| (Role::Store, host));
        store.chain(self.builder.iter().map(|host| (Role::Builder, host)))
    }
}

/// The locket's topology: each host's name and id, the hosts of each role, and each unit with its
/// grant.
///
/// Records and decisions name a host by its id; the topology gives its name, for a person, and is
/// the one place an endpoint's id becomes a host's or a unit's ([`Topology::host`],
/// [`Topology::unit`]). [`Topology::new`] holds that each topic has one writer.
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
/// let topology = Topology::new(hosts, roles, Vec::new())?;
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
    units: Vec<Unit>,
}

/// A topology's fields as it is encoded, before they are checked.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fields {
    hosts: BTreeMap<Name, Id<Host>>,
    roles: Roles,
    #[serde(default)]
    units: Vec<Unit>,
}

impl TryFrom<Fields> for Topology {
    type Error = Error;

    fn try_from(fields: Fields) -> Result<Self> {
        Topology::new(fields.hosts, fields.roles, fields.units)
    }
}

impl From<Topology> for Fields {
    fn from(topology: Topology) -> Self {
        Fields {
            hosts: topology.hosts,
            roles: topology.roles,
            units: topology.units,
        }
    }
}

impl Topology {
    /// Returns the topology of `hosts`, `roles` and `units`, the units in order of their hosts'
    /// ids and their names.
    ///
    /// # Errors
    ///
    /// - [`Error::Host`] if a role names a host outside `hosts`.
    /// - [`Error::UnitHost`] if a unit runs on a host outside `hosts`.
    /// - [`Error::UnitTwice`] if two units share an id, or a host and a name.
    /// - [`Error::Core`] if a unit is granted appends to a core topic.
    /// - [`Error::Granted`] if two units are granted appends to one topic: a prefix of one
    ///   holds, or lies under, a prefix of the other.
    pub fn new(
        hosts: BTreeMap<Name, Id<Host>>,
        roles: Roles,
        mut units: Vec<Unit>,
    ) -> Result<Self> {
        if let Some((role, found)) = roles.iter().find(|(_, name)| !hosts.contains_key(*name)) {
            let found = found.clone();
            return Err(Error::Host { role, found });
        }
        let ids: BTreeSet<Id<Host>> = hosts.values().copied().collect();
        units.sort_by(|one, two| (one.host, &one.name).cmp(&(two.host, &two.name)));
        let (mut seen, mut named) = (BTreeSet::new(), BTreeSet::new());
        for (index, unit) in units.iter().enumerate() {
            let name = || unit.name.clone();
            if !ids.contains(&unit.host) {
                return Err(Error::UnitHost {
                    unit: name(),
                    found: unit.host,
                });
            }
            if !seen.insert(unit.id) || !named.insert((unit.host, &unit.name)) {
                return Err(Error::UnitTwice { unit: name() });
            }
            for prefix in &unit.grant.append {
                if crate::TOPICS.iter().any(|topic| prefix.contains(topic)) {
                    let prefix = prefix.clone();
                    return Err(Error::Core {
                        unit: name(),
                        prefix,
                    });
                }
                let others = units[index + 1..].iter();
                let granted =
                    others.flat_map(|other| other.grant.append.iter().map(move |p| (other, p)));
                if let Some((owner, other)) = granted
                    .into_iter()
                    .find(|(_, other)| prefix.overlaps(other))
                {
                    return Err(Error::Granted {
                        unit: name(),
                        prefix: prefix.clone(),
                        owner: owner.name.clone(),
                        other: other.clone(),
                    });
                }
            }
        }
        Ok(Topology {
            hosts,
            roles,
            units,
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

    /// Returns the units, in order of their hosts' ids and their names.
    #[must_use]
    pub fn units(&self) -> &[Unit] {
        &self.units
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

    /// Returns the unit whose endpoint is `endpoint`, if it is one of the topology's units.
    #[must_use]
    pub fn unit(&self, endpoint: &EndpointId) -> Option<&Unit> {
        let mut units = self.units.iter();
        units.find(|unit| EndpointId::from(unit.id) == *endpoint)
    }

    /// Returns the name of `host`, if it is one of the topology's hosts.
    #[must_use]
    pub fn name(&self, host: Id<Host>) -> Option<&Name> {
        let named = self.hosts.iter().find(|(_, id)| **id == host);
        named.map(|(name, _)| name)
    }

    /// Returns the host that holds the log.
    #[must_use]
    pub fn log(&self) -> Id<Host> {
        self.hosts[self.roles.log()]
    }

    /// Returns the providers of blobs: the store hosts and the builders.
    #[must_use]
    pub fn providers(&self) -> BTreeSet<Id<Host>> {
        let roles = self.roles.iter();
        roles.map(|(_, name)| self.hosts[name]).collect()
    }

    /// Returns whether `host` is one of the topology's hosts and holds `role`.
    #[must_use]
    pub fn holds(&self, host: Id<Host>, role: Role) -> bool {
        let mut held = self.roles.iter().filter(|(held, _)| *held == role);
        held.any(|(_, name)| self.hosts[name] == host)
    }
}
