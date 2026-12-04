//! [`Declaration`], the record of a published declaration, and its fold, [`Declarations`].

use std::collections::BTreeMap;
use std::fmt;

use identity::{Format, Host, Id, RelayUrl};
use log::{Payload, Record, Topic};
use nix::{Derivation, Platform, StorePath, System};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::closure::Closure;
use crate::error::{Error, Result};
use crate::grant::Unit;
use crate::job::Target;
use crate::topology::Topology;

/// The fold of the `declaration` topic to its newest record: `log.fold(Declaration::newest)`.
pub type Declarations = watch::Receiver<Option<Record<Declaration>>>;

/// The record of a published declaration: what every principal must know of the others. The
/// locket's [`Topology`], its hosts, store hosts and units with their grants; the [`Build`] of
/// each host's system; and the relay every endpoint of the locket homes on. An operator appends
/// it; the newest is the locket's declaration.
///
/// Each build is of a host of the topology, on a platform one of its builders has:
/// [`Declaration::new`] holds this, and deserializing goes through it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Fields", into = "Fields")]
pub struct Declaration {
    topology: Topology,
    builds: BTreeMap<Id<Host>, Build>,
    relay: Option<RelayUrl>,
}

/// A declaration's fields as it is encoded, before they are checked.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fields {
    topology: Topology,
    builds: BTreeMap<Id<Host>, Build>,
    #[serde(default)]
    relay: Option<RelayUrl>,
}

impl TryFrom<Fields> for Declaration {
    type Error = Error;

    fn try_from(fields: Fields) -> Result<Self> {
        Ok(Declaration::new(fields.topology, fields.builds)?.with_relay(fields.relay))
    }
}

impl From<Declaration> for Fields {
    fn from(declaration: Declaration) -> Self {
        Fields {
            topology: declaration.topology,
            builds: declaration.builds,
            relay: declaration.relay,
        }
    }
}

/// One host's system as `locket deploy` evaluated it, built by a job on a builder of its
/// platform.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Build {
    /// The system's derivation: its `.drv` file and the toplevel it builds.
    pub derivation: Derivation<System>,
    /// The closure of the `.drv` file: every derivation and source the system is built from.
    pub closure: Closure,
    /// The platform the system runs and builds on, the host's.
    pub platform: Platform,
}

impl Build {
    /// Returns the system the derivation builds.
    #[must_use]
    pub fn system(&self) -> System {
        System::from(&self.derivation)
    }

    /// Returns the `.drv` file, by which a job's target is the build's.
    #[must_use]
    pub fn drv_path(&self) -> &StorePath {
        self.derivation.drv_path()
    }

    /// Returns the build as a job's target.
    #[must_use]
    pub fn target(&self) -> Target {
        Target {
            derivation: self.derivation.clone().cast(),
            closure: self.closure,
        }
    }
}

impl Format for Declaration {
    const NAME: &'static str = "a declaration";
}

impl Payload for Declaration {
    const TOPIC: Topic = Topic::from_static("declaration");
}

impl Declaration {
    /// Returns the declaration of `topology` and `builds`, each host's build by its id, on n0's
    /// relays.
    ///
    /// # Errors
    ///
    /// - [`Error::Build`] if a build is of a host outside the topology.
    /// - [`Error::Unbuildable`] if a build is of a platform no builder has
    ///   ([`Declaration::builders`]).
    pub fn new(topology: Topology, builds: BTreeMap<Id<Host>, Build>) -> Result<Self> {
        if let Some(&found) = builds.keys().find(|host| topology.name(**host).is_none()) {
            return Err(Error::Build { found });
        }
        let declaration = Declaration {
            topology,
            builds,
            relay: None,
        };
        let mut builds = declaration.builds.iter();
        if let Some((&host, build)) =
            builds.find(|(_, build)| declaration.builders(build.platform).next().is_none())
        {
            return Err(Error::Unbuildable {
                host,
                platform: build.platform,
            });
        }
        Ok(declaration)
    }

    /// Returns the declaration homing every endpoint on `relay`, or on n0's relays for `None`.
    #[must_use]
    pub fn with_relay(self, relay: Option<RelayUrl>) -> Self {
        Declaration { relay, ..self }
    }

    /// Returns the relay every endpoint homes on, or `None` for n0's relays.
    #[must_use]
    pub fn relay(&self) -> Option<&RelayUrl> {
        self.relay.as_ref()
    }

    /// Returns the hosts, the store hosts and the units.
    #[must_use]
    pub fn topology(&self) -> &Topology {
        &self.topology
    }

    /// Returns the build of each host's system, by the host's id.
    #[must_use]
    pub fn builds(&self) -> &BTreeMap<Id<Host>, Build> {
        &self.builds
    }

    /// Folds `record` in as the newest.
    pub fn newest(newest: &mut Option<Record<Declaration>>, record: Record<Declaration>) {
        *newest = Some(record);
    }

    /// Returns the build this declaration names for `host`.
    #[must_use]
    pub fn build(&self, host: Id<Host>) -> Option<&Build> {
        self.builds.get(&host)
    }

    /// Returns whether this declaration names `system` for any host.
    ///
    /// Installing or building a system the newest `Declaration` names for no host is work no host
    /// waits for.
    #[must_use]
    pub fn names(&self, system: &System) -> bool {
        self.builds.values().any(|build| build.system() == *system)
    }

    /// Returns the builders of `platform`: each builder unit on a host whose build is of the
    /// platform.
    pub fn builders(&self, platform: Platform) -> impl Iterator<Item = &Unit> {
        let builders = self.topology.builders();
        builders.filter(move |unit| {
            self.build(unit.host)
                .is_some_and(|b| b.platform == platform)
        })
    }
}

impl fmt::Display for Declaration {
    /// Writes `hosts <name>: <system> on <platform>, ...` in the order of the hosts' names.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "hosts")?;
        let hosts = self.topology.hosts().iter();
        let builds = hosts.filter_map(|(name, host)| Some((name, self.builds.get(host)?)));
        for (index, (name, build)) in builds.enumerate() {
            let separator = if index == 0 { " " } else { ", " };
            let (system, platform) = (build.derivation.out_path(), build.platform);
            write!(f, "{separator}{name}: {system} on {platform}")?;
        }
        Ok(())
    }
}
