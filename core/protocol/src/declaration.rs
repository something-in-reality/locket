//! [`Declaration`], the record of a published declaration, and its fold, [`Declarations`].

use std::collections::BTreeMap;
use std::fmt;

use identity::{Format, Host, Id, RelayUrl};
use log::{Payload, Record};
use nix::{Derivation, System};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::closure::Closure;
use crate::error::{Error, Result};
use crate::topology::{Role, Topology};

/// The fold of the `declaration` topic to its newest record: `log.fold(Declaration::newest)`.
pub type Declarations = watch::Receiver<Option<Record<Declaration>>>;

/// The record of a published declaration: the locket's topology, the build of each host's
/// system, and the relay every endpoint of the locket homes on. A signed `locket` process
/// appends it; the newest is the locket's declaration.
///
/// Each build is of a host of the topology, by a builder its roles name or by the host itself.
/// [`Declaration::new`] holds this, and deserializing goes through it.
///
/// Its format has two versions: version 1, the topology and the builds, and version 2, which
/// adds the relay. A declaration encodes as version 2 when it states its relay
/// ([`Declaration::with_relay`]) and as version 1 otherwise; both decode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "Fields", try_from = "Fields")]
pub struct Declaration {
    topology: Topology,
    builds: BTreeMap<Id<Host>, Build>,
    relay: Option<Option<RelayUrl>>,
}

/// A declaration's fields, version 1's: the topology and the builds.
#[derive(Serialize, Deserialize)]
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

impl From<Declaration> for Fields {
    fn from(declaration: Declaration) -> Self {
        Fields {
            topology: declaration.topology,
            builds: declaration.builds,
        }
    }
}

/// A declaration of version 1, as its format encodes it.
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct First(Declaration);

impl Format for First {
    const NAME: &'static str = "a declaration";
}

/// A declaration of version 2, as its format encodes it: the topology, the builds and the
/// relay.
#[derive(Clone, Serialize, Deserialize)]
#[serde(into = "Relayed", try_from = "Relayed")]
struct Second(Declaration);

impl Format for Second {
    const NAME: &'static str = "a declaration";
    const VERSION: u32 = 2;
}

/// Version 2's fields.
#[derive(Serialize, Deserialize)]
struct Relayed {
    topology: Topology,
    builds: BTreeMap<Id<Host>, Build>,
    relay: Option<RelayUrl>,
}

impl TryFrom<Relayed> for Second {
    type Error = Error;

    fn try_from(fields: Relayed) -> Result<Self> {
        let declaration = Declaration::new(fields.topology, fields.builds)?;
        Ok(Second(declaration.with_relay(fields.relay)))
    }
}

impl From<Second> for Relayed {
    fn from(Second(declaration): Second) -> Self {
        Relayed {
            topology: declaration.topology,
            builds: declaration.builds,
            relay: declaration.relay.flatten(),
        }
    }
}

/// One host's system as `locket deploy` evaluated it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Build {
    /// The system's derivation: its `.drv` file and the toplevel it builds.
    pub derivation: Derivation<System>,
    /// The closure of the `.drv` file: every derivation and source the system is built from.
    pub closure: Closure,
    /// The builder that builds the system, or none: a darwin host builds its own
    /// ([`Ref::next`](crate::fold::Ref::next)), and a locket without builders builds no NixOS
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

    /// Returns version 2's encoding when the declaration states its relay, and version 1's
    /// otherwise.
    fn encode(&self) -> Vec<u8> {
        match self.relay {
            Some(_) => Second(self.clone()).encode(),
            None => First(self.clone()).encode(),
        }
    }

    /// Decodes a declaration of version 1 or 2.
    ///
    /// # Errors
    ///
    /// [`identity::Error::Version`] if the bytes are of a later version, and
    /// [`identity::Error::Decode`] if they are not the encoding of a declaration.
    fn decode(bytes: &[u8]) -> identity::Result<Self> {
        match First::decode(bytes) {
            Err(identity::Error::Version { found: 2, .. }) => Ok(Second::decode(bytes)?.0),
            decoded => Ok(decoded?.0),
        }
    }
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
        Ok(Declaration {
            topology,
            builds,
            relay: None,
        })
    }

    /// Returns the declaration stating `relay`, the relay the locket declares, or `None` for a
    /// locket on n0's relays.
    #[must_use]
    pub fn with_relay(self, relay: Option<RelayUrl>) -> Self {
        Declaration {
            relay: Some(relay),
            ..self
        }
    }

    /// Returns the relay the declaration states, `Some(None)` for n0's relays, or `None` if it
    /// states none, as a declaration of version 1 does.
    #[must_use]
    pub fn relay(&self) -> Option<Option<&RelayUrl>> {
        self.relay.as_ref().map(Option::as_ref)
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
