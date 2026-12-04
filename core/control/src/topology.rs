//! [`Topology`], the locket's hosts, the [`Roles`] of `[locket] store`, and its units.

use std::collections::{BTreeMap, BTreeSet};

use identity::{EndpointId, Host, Id, Name};
use nix::Platform;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::grant::Unit;
use log::Prefix;

/// The store hosts of `[locket] store`, by name, which hold the blob store and follow the log,
/// the first leading the log, each named once. Every other role is a host's system's: a builder
/// is the core's unit `builder` ([`Unit::is_builder`]).
///
/// # Examples
///
/// ```
/// use control::Roles;
///
/// let roles = Roles::new(vec!["b".parse()?, "a".parse()?])?;
/// assert_eq!(roles.log().as_str(), "b");
/// assert_eq!(roles.store().len(), 2);
/// assert!(Roles::new(vec![]).is_err());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Declared", deny_unknown_fields)]
pub struct Roles {
    store: Vec<Name>,
}

/// The roles as encoded, before [`Roles::new`] checks them.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Declared {
    store: Vec<Name>,
}

impl TryFrom<Declared> for Roles {
    type Error = Error;

    fn try_from(declared: Declared) -> Result<Self> {
        Roles::new(declared.store)
    }
}

impl Roles {
    /// Returns the roles of `store`, the store hosts, the first leading the log.
    ///
    /// # Errors
    ///
    /// [`Error::NoStore`] if `store` is empty, and [`Error::Twice`] if it names a host twice.
    pub fn new(store: Vec<Name>) -> Result<Self> {
        if store.is_empty() {
            return Err(Error::NoStore);
        }
        let mut seen = BTreeSet::new();
        if let Some(twice) = store.iter().find(|host| !seen.insert(*host)) {
            let found = twice.clone();
            return Err(Error::Twice { found });
        }
        Ok(Roles { store })
    }

    /// Returns the host that leads the log, the first store host.
    #[must_use]
    pub fn log(&self) -> &Name {
        &self.store[0]
    }

    /// Returns the store hosts, the log's first.
    #[must_use]
    pub fn store(&self) -> &[Name] {
        &self.store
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
/// use control::{Roles, Topology};
///
/// let server = "6a35dfdf21c63fe1292e01d2ac3ddc9174b6f7a456bead63d2c4f848189c6d4b".parse()?;
/// let roles = Roles::new(vec!["server".parse()?])?;
/// let hosts = BTreeMap::from([("server".parse()?, server)]);
/// let topology = Topology::new(hosts, roles, Vec::new())?;
///
/// assert_eq!(topology.name(server).map(|name| name.as_str()), Some("server"));
/// assert_eq!(topology.host(&server.into()), Some(server));
/// assert_eq!(topology.providers(), BTreeSet::from([server.into()]));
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
    /// - [`Error::Host`] if `store` names a host outside `hosts`.
    /// - [`Error::UnitHost`] if a unit runs on a host outside `hosts`.
    /// - [`Error::UnitTwice`] if two units share an id, or a host and a name.
    /// - [`Error::BuilderGrant`] if the unit `builder` is granted appends: the core's rule
    ///   grants its own.
    /// - [`Error::Core`] if a unit is granted appends to a core topic.
    /// - [`Error::Granted`] if two units are granted appends to one topic: a prefix of one
    ///   holds, or lies under, a prefix of the other.
    pub fn new(
        hosts: BTreeMap<Name, Id<Host>>,
        roles: Roles,
        mut units: Vec<Unit>,
    ) -> Result<Self> {
        if let Some(found) = roles.store().iter().find(|name| !hosts.contains_key(*name)) {
            let found = found.clone();
            return Err(Error::Host { found });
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
            if let Some(prefix) = unit.grant.append.first().filter(|_| unit.is_builder()) {
                return Err(Error::BuilderGrant {
                    host: unit.host,
                    prefix: prefix.clone(),
                });
            }
            for prefix in &unit.grant.append {
                if crate::TOPICS
                    .iter()
                    .any(|topic| prefix.overlaps(&Prefix::from(topic.clone())))
                {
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

    /// Returns the host that leads the log.
    #[must_use]
    pub fn log(&self) -> Id<Host> {
        self.hosts[self.roles.log()]
    }

    /// Refuses a host of `platforms`, each host's platform by its id, whose platform no builder
    /// has: no unit `builder` runs on a host of that platform.
    ///
    /// # Errors
    ///
    /// [`Error::Unbuildable`] naming the first such host by name, and its platform.
    pub fn buildable(&self, platforms: &BTreeMap<Id<Host>, Platform>) -> Result<()> {
        let builders = self.builders().filter_map(|unit| platforms.get(&unit.host));
        let built: BTreeSet<Platform> = builders.copied().collect();
        let mut hosts = self.hosts.iter();
        let unbuilt = hosts.find_map(|(name, id)| {
            let platform = *platforms.get(id)?;
            (!built.contains(&platform)).then(|| (name.clone(), platform))
        });
        match unbuilt {
            Some((host, platform)) => Err(Error::Unbuildable { host, platform }),
            None => Ok(()),
        }
    }

    /// Returns the builders: each unit named `builder`, on any host.
    pub fn builders(&self) -> impl Iterator<Item = &Unit> {
        self.units.iter().filter(|unit| unit.is_builder())
    }

    /// Returns the providers of blobs: the store hosts and the builders.
    #[must_use]
    pub fn providers(&self) -> BTreeSet<EndpointId> {
        let store = self.roles.store().iter();
        let store = store.map(|name| EndpointId::from(self.hosts[name]));
        let builders = self.builders().map(|unit| EndpointId::from(unit.id));
        store.chain(builders).collect()
    }

    /// Returns whether `host` is one of the store hosts.
    #[must_use]
    pub fn stores(&self, host: Id<Host>) -> bool {
        let mut store = self.roles.store().iter();
        store.any(|name| self.hosts[name] == host)
    }
}
