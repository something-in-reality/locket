//! [`Declaration`], the record of a published declaration, with each host's [`Build`]: a `Format`
//! on the `declaration` topic, and `Display` as one line. [`Declarations`] is the topic's fold.

use std::collections::BTreeMap;
use std::fmt;

use closure::Closure;
use identity::{Cluster, EndpointId, Format, Host, Id, Name};
use log::{Payload, Record};
use nix::{Derivation, System};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::error::{Error, Result};
use crate::topology::Topology;

/// The fold of the `declaration` topic to its newest record, the cluster's declaration:
/// `log.fold(Declaration::newest)`.
pub type Declarations = watch::Receiver<Option<Record<Declaration>>>;

/// The record of a published declaration, which a `belmont` process the cluster's key signed
/// appends: the cluster's topology, and the build of each host's system. The newest
/// `Declaration` is the cluster's declaration.
///
/// Each build is of a host of the topology, by a builder its roles name: [`Declaration::new`]
/// holds it, and serde reads through it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Fields")]
pub struct Declaration {
    topology: Topology,
    builds: BTreeMap<Name, Build>,
}

/// A declaration's fields before they parse.
#[derive(Deserialize)]
struct Fields {
    topology: Topology,
    builds: BTreeMap<Name, Build>,
}

impl TryFrom<Fields> for Declaration {
    type Error = Error;

    fn try_from(fields: Fields) -> Result<Self> {
        Declaration::new(fields.topology, fields.builds)
    }
}

/// One host's system as `belmont apply` evaluated it: the derivation, whose output is the system,
/// the derivation's closure in the object store, and the builder that builds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Build {
    /// The system's derivation: its `.drv` file and the toplevel it builds.
    pub derivation: Derivation<System>,
    /// The closure of the derivation's `.drv` file: every derivation and source the system is
    /// built from.
    pub closure: Closure,
    /// The builder that builds the system, or none when the cluster declares no builder.
    pub builder: Option<Name>,
}

impl Build {
    /// Returns the system the derivation builds.
    #[must_use]
    pub fn system(&self) -> System {
        System::from(self.derivation.out_path().clone())
    }
}

impl Format for Declaration {
    const NAME: &'static str = "a declaration";
    const VERSION: u32 = 2;
}

impl Declaration {
    /// Returns the declaration of `topology` and `builds`, the build of each host's system by
    /// the host's name.
    ///
    /// # Errors
    ///
    /// [`Error::Build`] when a build is of a host outside the topology, and [`Error::Builder`]
    /// when a build names a builder the topology's roles lack.
    pub fn new(topology: Topology, builds: BTreeMap<Name, Build>) -> Result<Self> {
        for (host, build) in &builds {
            if !topology.hosts().contains_key(host) {
                return Err(Error::Build {
                    found: host.clone(),
                });
            }
            if let Some(builder) = &build.builder
                && !topology.roles().builder().contains(builder)
            {
                return Err(Error::Builder {
                    host: host.clone(),
                    found: builder.clone(),
                });
            }
        }
        Ok(Declaration { topology, builds })
    }

    /// Returns the hosts and their roles.
    #[must_use]
    pub fn topology(&self) -> &Topology {
        &self.topology
    }

    /// Returns the build of each host's system, by the host's name.
    #[must_use]
    pub fn builds(&self) -> &BTreeMap<Name, Build> {
        &self.builds
    }

    /// Folds `record` in as the newest.
    pub fn newest(newest: &mut Option<Record<Declaration>>, record: Record<Declaration>) {
        *newest = Some(record);
    }

    /// Returns the build this declaration names for `host`, a host of its topology.
    #[must_use]
    pub fn build(&self, host: Id<Host>) -> Option<&Build> {
        let name = self.topology.name(&EndpointId::from(host))?;
        self.builds.get(name)
    }

    /// Returns whether this declaration names `system` for a host: the system that host's
    /// derivation builds. An installation or a build of a system the newest `Declaration` names
    /// for no host is work no host waits for.
    #[must_use]
    pub fn names(&self, system: &System) -> bool {
        self.builds.values().any(|build| build.system() == *system)
    }

    /// Returns the id of the builder this declaration assigns `host`'s build, a host of its
    /// topology.
    #[must_use]
    pub fn builder(&self, host: Id<Host>) -> Option<Id<Host>> {
        let builder = self.build(host)?.builder.as_ref()?;
        Some(self.topology.hosts()[builder])
    }

    /// Returns each host whose build this declaration assigns to `builder`, with its build, in the
    /// order of the hosts' names.
    pub fn assigned(&self, builder: Id<Host>) -> impl Iterator<Item = (Id<Host>, &Build)> {
        let hosts = self.topology.hosts();
        self.builds
            .iter()
            .filter(move |(_, build)| {
                build
                    .builder
                    .as_ref()
                    .is_some_and(|name| hosts[name] == builder)
            })
            .map(|(name, build)| (hosts[name], build))
    }
}

impl Payload for Declaration {
    const TOPIC: &'static str = "declaration";
    type Author = Cluster;
}

impl fmt::Display for Declaration {
    /// Writes `hosts <name>: <system> by <builder>, ...`, each build in the order of the hosts'
    /// names, `by none` for a build without a builder.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "hosts")?;
        for (index, (name, build)) in self.builds.iter().enumerate() {
            let separator = if index == 0 { " " } else { ", " };
            write!(f, "{separator}{name}: {} by ", build.derivation.out_path())?;
            match &build.builder {
                Some(builder) => write!(f, "{builder}")?,
                None => write!(f, "none")?,
            }
        }
        Ok(())
    }
}
