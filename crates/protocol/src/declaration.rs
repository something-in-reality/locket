//! [`Declaration`], the record of a published declaration, and its fold, [`Declarations`].

use std::collections::BTreeMap;
use std::fmt;

use identity::{Format, Host, Id};
use log::{Payload, Record};
use nix::{Derivation, System};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::closure::Closure;
use crate::error::{Error, Result};
use crate::topology::{Role, Topology};

/// The fold of the `declaration` topic to its newest record: `log.fold(Declaration::newest)`.
pub type Declarations = watch::Receiver<Option<Record<Declaration>>>;

/// The record of a published declaration: the cluster's topology and the build of each host's
/// system. A signed `belmont` process appends it; the newest is the cluster's declaration.
///
/// Each build is of a host of the topology, by a builder its roles name or by the host itself.
/// [`Declaration::new`] holds this, and deserializing goes through it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Fields")]
pub struct Declaration {
    topology: Topology,
    builds: BTreeMap<Id<Host>, Build>,
}

/// A declaration's fields before they parse.
#[derive(Deserialize)]
struct Fields {
    topology: Topology,
    builds: BTreeMap<Id<Host>, Build>,
}

impl TryFrom<Fields> for Declaration {
    type Error = Error;

    fn try_from(fields: Fields) -> Result<Self> {
        Declaration::new(fields.topology, fields.builds)
    }
}

/// One host's system as `belmont apply` evaluated it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Build {
    /// The system's derivation: its `.drv` file and the toplevel it builds.
    pub derivation: Derivation<System>,
    /// The closure of the `.drv` file: every derivation and source the system is built from.
    pub closure: Closure,
    /// The builder that builds the system, or none: a darwin host builds its own
    /// ([`Ref::next`](crate::fold::Ref::next)), and a cluster without builders builds no NixOS
    /// host's.
    pub builder: Option<Id<Host>>,
}

impl Build {
    /// Returns the system the derivation builds.
    #[must_use]
    pub fn system(&self) -> System {
        System::from(&self.derivation)
    }
}

impl Format for Declaration {
    const NAME: &'static str = "a declaration";
}

impl Declaration {
    /// Returns the declaration of `topology` and `builds`, each host's build by its id.
    ///
    /// # Errors
    ///
    /// [`Error::Build`] if a build is of a host outside the topology, and [`Error::Builder`] if a
    /// build names a builder the topology's roles lack.
    pub fn new(topology: Topology, builds: BTreeMap<Id<Host>, Build>) -> Result<Self> {
        for (&host, build) in &builds {
            let Some(name) = topology.name(host) else {
                return Err(Error::Build { found: host });
            };
            if let Some(found) = build.builder
                && !topology.holds(found, Role::Builder)
            {
                let host = name.clone();
                return Err(Error::Builder { host, found });
            }
        }
        Ok(Declaration { topology, builds })
    }

    /// Returns the hosts and their roles.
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
    pub(crate) fn build(&self, host: Id<Host>) -> Option<&Build> {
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

    /// Returns the builder this declaration assigns `host`'s build.
    #[must_use]
    pub fn builder(&self, host: Id<Host>) -> Option<Id<Host>> {
        self.build(host)?.builder
    }

    /// Returns each host whose build this declaration assigns to `builder`, with its build, by
    /// id.
    pub fn assigned(&self, builder: Id<Host>) -> impl Iterator<Item = (Id<Host>, &Build)> {
        let assigned = move |(_, build): &(&Id<Host>, &Build)| build.builder == Some(builder);
        let builds = self.builds.iter().filter(assigned);
        builds.map(|(host, build)| (*host, build))
    }
}

impl Payload for Declaration {
    const TOPIC: &'static str = "declaration";
}

impl fmt::Display for Declaration {
    /// Writes `hosts <name>: <system> by <builder>, ...` in the order of the hosts' names, with
    /// `by none` for a build without a builder.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "hosts")?;
        let hosts = self.topology.hosts().iter();
        let builds = hosts.filter_map(|(name, host)| Some((name, self.builds.get(host)?)));
        for (index, (name, build)) in builds.enumerate() {
            let separator = if index == 0 { " " } else { ", " };
            write!(f, "{separator}{name}: {} by ", build.derivation.out_path())?;
            match build
                .builder
                .and_then(|builder| self.topology.name(builder))
            {
                Some(builder) => write!(f, "{builder}")?,
                None => write!(f, "none")?,
            }
        }
        Ok(())
    }
}
